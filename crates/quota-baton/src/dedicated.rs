//! R3 implementation, deliberately private behind the cutover module boundary.
use super::*;
#[path = "account_alias.rs"]
mod account_alias;
#[path = "image_home.rs"]
mod image_home;
use crate::platform::claude_cache_ttl::{MainCacheTtl, Wiring, current_folder, decision_label};
use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};

const SHARED: &[&str] = &[
    "agents",
    "skills",
    "rules",
    "plugins",
    "mcp",
    "hooks",
    "memories",
    "vendor_imports",
];
const USAGE: &str = "`codex-qb`로 시작한 세션만 quota-baton을 거칩니다. 기존 `codex`·`codex-ib`·`codex-mz`·`codex-cpa`는 바뀌지 않습니다.";
const HERDR: &str = "herdr 창에서 `codex-qb` 세션을 재시작 후 이어 열려면 그 세션 ID를 `session-homes.json`에 `~/.codex-acct/qb`로 등록해야 합니다.";

pub(super) fn is_cpa_endpoint(url: &str) -> bool {
    // Deliberately small, strict authority parser; no DNS or ambient state.
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https") {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let Some((host, port)) = authority.rsplit_once(':') else {
        return false;
    };
    matches!(
        host.to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "[::1]"
    ) && port == "10100"
}

fn parse_config(paths: &CutoverPaths) -> Result<DocumentMut> {
    read_text(&paths.codex_config)?
        .parse()
        .map_err(|_| anyhow::anyhow!("Codex config 형식이 올바르지 않습니다"))
}

fn is_cpa_realtime_endpoint(url: &str) -> bool {
    is_cpa_endpoint(url)
        || url
            .strip_prefix("ws://")
            .is_some_and(|rest| is_cpa_endpoint(&format!("http://{rest}")))
        || url
            .strip_prefix("wss://")
            .is_some_and(|rest| is_cpa_endpoint(&format!("https://{rest}")))
}

/// R3.2 dedicated-only merge. Also usable on CURRENT journal-owned file bytes.
/// Never regenerate upgrade inputs from the default home.
pub(super) fn dedicated_codex_title_bytes(bytes: &[u8]) -> Result<Vec<u8>> {
    let text = std::str::from_utf8(strip_utf8_bom(bytes))
        .map_err(|_| anyhow::anyhow!("전용 Codex config 인코딩이 올바르지 않습니다"))?;
    let mut doc = text
        .parse::<DocumentMut>()
        .map_err(|_| anyhow::anyhow!("전용 Codex config 형식이 올바르지 않습니다"))?;
    if !doc.contains_key("tui") {
        doc["tui"] = toml_edit::Item::Table(toml_edit::Table::new());
    }
    let tui = doc
        .get_mut("tui")
        .and_then(toml_edit::Item::as_table_like_mut)
        .context("전용 Codex config의 tui가 테이블이 아닙니다")?;
    if tui
        .get("terminal_title")
        .and_then(toml_edit::Item::as_array)
        .is_some_and(|array| array.is_empty())
    {
        return Ok(bytes.to_vec());
    }
    let mut title = toml_edit::value(toml_edit::Array::new());
    if let Some(old) = tui
        .get("terminal_title")
        .and_then(toml_edit::Item::as_value)
    {
        *title.as_value_mut().expect("array value").decor_mut() = old.decor().clone();
    }
    tui.insert("terminal_title", title);
    let mut result = Vec::new();
    if bytes.starts_with(b"\xef\xbb\xbf") {
        result.extend_from_slice(b"\xef\xbb\xbf");
    }
    result.extend_from_slice(doc.to_string().as_bytes());
    Ok(result)
}

/// Patch only the owned root.env member; preserve all other bytes and ordering.
pub(super) fn dedicated_claude_title_bytes(bytes: &[u8]) -> Result<Vec<u8>> {
    let invalid = || anyhow::anyhow!("전용 Claude settings 형식이 올바르지 않습니다");
    let text = std::str::from_utf8(strip_utf8_bom(bytes)).map_err(|_| invalid())?;
    let mut expected: Value = serde_json::from_str(text).map_err(|_| invalid())?;
    let root = expected
        .as_object_mut()
        .context("전용 Claude settings가 객체가 아닙니다")?;
    let env = root
        .entry("env")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .context("전용 Claude settings의 env가 객체가 아닙니다")?;
    if env
        .get("CLAUDE_CODE_DISABLE_TERMINAL_TITLE")
        .and_then(Value::as_str)
        == Some("1")
    {
        return Ok(bytes.to_vec());
    }
    env.insert(
        "CLAUDE_CODE_DISABLE_TERMINAL_TITLE".into(),
        Value::String("1".into()),
    );
    let root_start = text
        .bytes()
        .position(|byte| !byte.is_ascii_whitespace())
        .ok_or_else(invalid)?;
    let members = json_member_spans(&text[root_start..]).ok_or_else(invalid)?;
    let mut patched = text.to_owned();
    if let Some(member) = members.iter().find(|member| member.0 == "env") {
        let start = root_start + member.2;
        let object = &text[start..root_start + member.3];
        let env_members = json_member_spans(object).ok_or_else(invalid)?;
        if let Some(member) = env_members
            .iter()
            .find(|member| member.0 == "CLAUDE_CODE_DISABLE_TERMINAL_TITLE")
        {
            patched.replace_range(start + member.2..start + member.3, "\"1\"");
        } else {
            let insertion = format!(
                "{}\"CLAUDE_CODE_DISABLE_TERMINAL_TITLE\":\"1\"",
                if env_members.is_empty() { "" } else { "," }
            );
            let position = start + env_members.last().map_or(1, |member| member.3);
            patched.insert_str(position, &insertion);
        }
    } else {
        let insertion = format!(
            "{}\"env\":{{\"CLAUDE_CODE_DISABLE_TERMINAL_TITLE\":\"1\"}}",
            if members.is_empty() { "" } else { "," }
        );
        let position = root_start + members.last().map_or(1, |member| member.3);
        patched.insert_str(position, &insertion);
    }
    // Check semantics as well as spans, without serializing any unrelated value.
    let actual: Value = serde_json::from_str(&patched).map_err(|_| invalid())?;
    if actual != expected {
        return Err(invalid());
    }
    let mut result = Vec::new();
    if bytes.starts_with(b"\xef\xbb\xbf") {
        result.extend_from_slice(b"\xef\xbb\xbf");
    }
    result.extend_from_slice(patched.as_bytes());
    Ok(result)
}

fn config_bytes(paths: &CutoverPaths, port: u16) -> Result<Vec<u8>> {
    let mut doc = parse_config(paths)?;
    doc.remove("model_catalog_json");
    for key in [
        "realtime_base_url",
        "realtime_api_base_url",
        "realtime_ws_base_url",
        "experimental_realtime_ws_base_url",
        "experimental_realtime_webrtc_call_base_url",
    ] {
        if doc
            .get(key)
            .and_then(toml_edit::Item::as_str)
            .is_some_and(is_cpa_realtime_endpoint)
        {
            doc.remove(key);
        }
    }
    let selected = doc
        .get("model_provider")
        .and_then(toml_edit::Item::as_str)
        .map(str::to_owned);
    let mut removed = Vec::new();
    if let Some(providers) = doc
        .get_mut("model_providers")
        .and_then(toml_edit::Item::as_table_like_mut)
    {
        removed.extend(
            providers
                .iter()
                .filter(|(_, provider)| {
                    provider
                        .get("base_url")
                        .and_then(toml_edit::Item::as_str)
                        .is_some_and(is_cpa_endpoint)
                })
                .map(|(name, _)| name.to_owned()),
        );
        for name in &removed {
            providers.remove(name);
        }
    }
    // A retained provider could override the new top-level URL. Fail rather
    // than silently launching a dedicated home that bypasses quota-baton.
    if let Some(selected) = selected
        && selected != "openai"
    {
        if removed.contains(&selected) {
            doc.remove("model_provider");
        } else {
            bail!("선택된 비 CPA model_provider는 별도 홈 모드와 함께 사용할 수 없습니다");
        }
    }
    let effective = doc
        .get("model_provider")
        .and_then(toml_edit::Item::as_str)
        .unwrap_or("openai");
    if doc
        .get("model_providers")
        .and_then(|providers| providers.get(effective))
        .is_some()
    {
        bail!("선택된 사용자 정의 model_provider가 별도 홈 연결을 우회할 수 있어 중단했습니다");
    }
    doc["log_dir"] = toml_edit::value(paths.codex_qb_home.join("log").to_string_lossy().as_ref());
    doc["openai_base_url"] = toml_edit::value(codex_base_url(port));
    let trust = doc
        .get("hooks")
        .and_then(|h| h.get("state"))
        .and_then(toml_edit::Item::as_table_like)
        .and_then(|state| {
            state.iter().find_map(|(key, item)| {
                key.ends_with("hooks.json:session_start:0:0")
                    .then(|| item.get("trusted_hash").cloned())
                    .flatten()
            })
        });
    if let Some(hash) = trust {
        let key = format!(
            "{}:session_start:0:0",
            paths.codex_qb_home.join("hooks.json").display()
        );
        doc["hooks"]["state"][key.as_str()]["trusted_hash"] = hash;
    }
    let text = doc.to_string();
    let reparsed = text
        .parse::<DocumentMut>()
        .map_err(|_| anyhow::anyhow!("dedicated config 생성에 실패했습니다"))?;
    if reparsed
        .get("openai_base_url")
        .and_then(toml_edit::Item::as_str)
        != Some(codex_base_url(port).as_str())
    {
        bail!("dedicated config의 최상위 endpoint가 올바르지 않습니다");
    }
    dedicated_codex_title_bytes(text.as_bytes())
}

fn launcher() -> Result<Vec<u8>> {
    launcher_with_helper(&std::env::current_exe()?)
}

fn managed_launcher(paths: &CutoverPaths, command: Option<&Path>) -> Result<Vec<u8>> {
    let Some(command) = command else {
        return launcher();
    };
    anyhow::ensure!(safe_command_path(command), "Codex 실행 경로를 확인하세요");
    if paths.official_codex().as_deref() == Some(command) {
        let helper = std::env::current_exe()?;
        anyhow::ensure!(
            safe_command_path(&helper),
            "quota-baton 실행 파일 경로를 확인해 주세요"
        );
        return Ok(crate::launcher_script::codex_standalone_launcher_bytes(
            &helper,
        ));
    }
    let template = String::from_utf8(launcher()?)?;
    Ok(template
        .replace(
            r"%APPDATA%\npm\codex.cmd",
            command.to_str().context("Codex 실행 경로를 확인하세요")?,
        )
        .into_bytes())
}

fn launcher_with_helper(helper: &Path) -> Result<Vec<u8>> {
    if !safe_command_path(helper) {
        bail!("quota-baton 실행 파일 경로를 확인해 주세요");
    }
    Ok(crate::launcher_script::codex_launcher_bytes(helper))
}

// Collect credentials by key, then redact their known values everywhere they recur.
// Parsed sources never appear in parser error chains or reports.
fn string_patterns(value: &str, out: &mut Vec<String>) {
    let quoted = serde_json::to_string(value).expect("JSON string serialization");
    if value.len() >= 8 {
        out.push(value.to_owned());
        out.push(quoted[1..quoted.len() - 1].to_owned());
    }
    out.push(quoted);
}

fn toml_strings(root: &toml_edit::Item, out: &mut Vec<String>) {
    fn value(v: &toml_edit::Value, secret: bool, out: &mut Vec<String>) {
        if secret && let Some(s) = v.as_str() {
            string_patterns(s, out);
            out.push(v.to_string().trim().to_owned());
        }
        if let Some(a) = v.as_array() {
            for v in a {
                value(v, secret, out);
            }
        }
        if let Some(t) = v.as_inline_table() {
            for (key, v) in t {
                value(v, secret || secret_diff_key(key), out);
            }
        }
    }
    fn walk(item: &toml_edit::Item, secret: bool, out: &mut Vec<String>) {
        if let Some(v) = item.as_value() {
            value(v, secret, out);
        }
        if let Some(t) = item.as_table_like() {
            for (key, v) in t.iter() {
                if key == "projects"
                    && let Some(projects) = v.as_table_like()
                {
                    // Project paths are structural identifiers, not credential keys.
                    for (_, project) in projects.iter() {
                        walk(project, secret, out);
                    }
                } else {
                    walk(v, secret || secret_diff_key(key), out);
                }
            }
        }
        if let Some(a) = item.as_array_of_tables() {
            for t in a {
                for (key, v) in t {
                    walk(v, secret || secret_diff_key(key), out);
                }
            }
        }
    }
    walk(root, false, out);
}
fn json_strings(value: &Value, out: &mut Vec<String>) {
    fn walk(value: &Value, secret: bool, out: &mut Vec<String>) {
        match value {
            Value::String(s) if secret => string_patterns(s, out),
            Value::Array(a) => {
                for v in a {
                    walk(v, secret, out);
                }
            }
            Value::Object(o) => {
                for (key, v) in o {
                    walk(v, secret || secret_diff_key(key), out);
                }
            }
            _ => {}
        }
    }
    walk(value, false, out);
}
fn redact_once(input: &str, patterns: &[String]) -> String {
    let mut patterns = patterns
        .iter()
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    patterns.sort_unstable_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    patterns.dedup();
    let mut result = String::with_capacity(input.len());
    let mut position = 0;
    while position < input.len() {
        // Read only the original input. Generated markers are never searched.
        if let Some(pattern) = patterns
            .iter()
            .find(|pattern| input[position..].starts_with(**pattern))
        {
            // Quoted lexical patterns must remain valid JSON/TOML values.
            if (pattern.starts_with('"') && pattern.ends_with('"'))
                || (pattern.starts_with('\'') && pattern.ends_with('\''))
            {
                result.push_str("\"<redacted>\"");
            } else {
                result.push_str("<redacted>");
            }
            position += pattern.len();
        } else {
            let character = input[position..]
                .chars()
                .next()
                .expect("remaining UTF-8 character");
            result.push(character);
            position += character.len_utf8();
        }
    }
    result
}

fn safe_diff(path: &Path, before: &[u8], after: &[u8], secrets: &[String]) -> Vec<String> {
    let before = redact_once(&String::from_utf8_lossy(before), secrets);
    let after = redact_once(&String::from_utf8_lossy(after), secrets);
    let mut diff = unified_diff(path, before.as_bytes(), after.as_bytes(), &[]);
    if before.is_empty() {
        diff[0] = format!("--- {} (없음)", path.display());
        diff[1] = format!("+++ {} (새로 만듦)", path.display());
    }
    diff
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
enum Kind {
    Directory,
    File,
    Junction,
    Hardlink,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct Identity {
    volume: u32,
    index: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Entry {
    path: PathBuf,
    kind: Kind,
    target: Option<PathBuf>,
    hash: String,
    identity: Option<Identity>,
    pending_identity: Option<Identity>,
    pending: Option<PathBuf>,
    /// Unproven scratch entries are reported, never adopted or removed.
    #[serde(default)]
    abandoned: Vec<PathBuf>,
    /// Protected bytes support retry without rereading a changed source/key.
    payload: Option<String>,
    /// Generated Qi baseline, separate from installed bytes containing local edits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    image_base: Option<String>,
    done: bool,
    removed: bool,
    #[serde(default)]
    original: Option<ExistingFile>,
    /// Independent from the original unwire backup; absent in R3 journals.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    upgrade: Option<Upgrade>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Upgrade {
    old_hash: String,
    old_identity: Identity,
    hash: String,
    payload: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct ExistingFile {
    hash: String,
    identity: Identity,
    payload: String,
    #[serde(default)]
    restoring: bool,
}
#[derive(Serialize, Deserialize)]
struct CommandRecord {
    path: PathBuf,
    hash: String,
    identity: Identity,
}
fn claude_home(paths: &CutoverPaths) -> Result<PathBuf> {
    Ok(paths
        .codex_qb_home
        .parent()
        .and_then(Path::parent)
        .context("사용자 홈 경로가 없습니다")?
        .join(".claude-qb"))
}
fn claude_launcher(command: &Path) -> Result<Vec<u8>> {
    claude_launcher_with_helper(command, &std::env::current_exe()?)
}
fn claude_launcher_with_helper(command: &Path, helper: &Path) -> Result<Vec<u8>> {
    if !safe_command_path(command) {
        bail!("PATH에서 안전한 Claude 실행 파일을 찾지 못했습니다. Claude 설치를 확인하세요");
    }
    if !safe_command_path(helper) {
        bail!("quota-baton 실행 파일 경로를 확인해 주세요");
    }
    Ok(format!(
        concat!(
            "@echo off\r\n",
            "setlocal DisableDelayedExpansion\r\n",
            "rem quota-baton Claude launcher\r\n",
            "set \"ERRORLEVEL=\"\r\n",
            "for /f \"tokens=2 delims=:\" %%P in ('chcp') do set \"QB_CODEPAGE=%%P\"\r\n",
            "chcp 65001 >nul\r\n",
            "for %%I in (.) do set \"QB_LAUNCHER_FOLDER=%%~nxI\"\r\n",
            "setlocal EnableDelayedExpansion\r\n",
            "title claude-qb · !QB_LAUNCHER_FOLDER!\r\n",
            "endlocal\r\n",
            "\"%SystemRoot%\\System32\\cmd.exe\" /d /v:off /s /c ^\"\"{}\" launch-client --command \"{}\" --settings \"%USERPROFILE%\\.claude-qb\\settings.json\" -- %*^\"\r\n",
            "set \"QB_EXIT=%errorlevel%\"\r\n",
            "chcp %QB_CODEPAGE% >nul\r\n",
            "endlocal & exit /b %QB_EXIT%\r\n",
        ),
        helper.display(),command.display()
    )
    .into_bytes())
}
const CLAUDE_UPDATED: &str = "Claude가 업데이트되었습니다 · 실행 경로는 그대로입니다";
const STANDALONE_LAUNCHER: &str =
    "Codex 실행기: 공식 단독 설치 형태를 그대로 두고 설치 기록에 실행 경로를 남깁니다";

/// A schema-3 journal still expects the npm-shim launcher, but codex-qb.cmd
/// may hold exactly that launcher converted to the official standalone shape. Accept it only when the same owned
/// file now equals `codex_standalone_launcher_bytes(helper)` for the helper
/// whose npm-shim launcher is the journaled hash, and the official command
/// exists. Returns that command and the accepted bytes.
fn standalone_launcher(
    paths: &CutoverPaths,
    m: &Manifest,
    e: &Entry,
) -> Result<Option<(PathBuf, Vec<u8>)>> {
    if m.schema != 3
        || m.mode != CodexMode::Dedicated
        || m.codex_command.is_some()
        || e.kind != Kind::File
        || e.upgrade.is_some()
        || e.path != m.npm.join("codex-qb.cmd")
        || !matches_entry(e, true)?
    {
        return Ok(None);
    }
    let Some(official) = paths.official_codex() else {
        return Ok(None);
    };
    if !safe_command_path(&official) || !fs::metadata(&official).is_ok_and(|f| f.is_file()) {
        return Ok(None);
    }
    let bytes = fs::read(&e.path)?;
    let Some(helper) = crate::launcher_script::standalone_helper(&bytes) else {
        return Ok(None);
    };
    if !safe_command_path(&helper)
        || hash_bytes(&crate::launcher_script::codex_launcher_bytes(&helper)) != e.hash
        || crate::launcher_script::codex_standalone_launcher_bytes(&helper) != bytes
    {
        return Ok(None);
    }
    Ok(Some((official, bytes)))
}

fn command_record(path: &Path) -> Result<CommandRecord> {
    if !safe_command_path(path) || !path.is_file() || reparse(path)? {
        bail!("Claude 실행 파일이 변경되었습니다. 먼저 unwire를 실행하세요");
    }
    ancestors_safe(path)?;
    Ok(CommandRecord {
        path: path.to_owned(),
        hash: hash_file(path)?,
        identity: identity(path)?,
    })
}

fn refreshed_command(record: &CommandRecord) -> Result<Option<CommandRecord>> {
    // The launcher binds to this safe path, not to a self-updater's bytes or ID.
    // Command records are observations only; they never confer unwire ownership.
    let current = command_record(&record.path)?;
    Ok((current.hash != record.hash || current.identity != record.identity).then_some(current))
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    codex_command: Option<PathBuf>,
    schema: u8,
    mode: CodexMode,
    #[serde(default = "legacy_claude_mode")]
    claude_mode: ClaudeMode,
    #[serde(default)]
    command: Option<CommandRecord>,
    home: PathBuf,
    /// Optional in pre-R12 schema-3 journals; never infer ownership.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    image_home: Option<PathBuf>,
    /// Qi extension is unfinished; original optional actions already completed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    image_install_pending: bool,
    /// Independent alias extension; original optional actions already completed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    alias_install_pending: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    account_aliases: Vec<account_alias::Record>,
    npm: PathBuf,
    claude: PathBuf,
    claude_before: String,
    claude_after: String,
    claude_original: String,
    claude_payload: String,
    claude_identity: Option<Identity>,
    claude_restored: bool,
    autostart: Option<OptionalActionJournal>,
    tasks: Vec<TaskJournal>,
    optional_restored: bool,
    retained: bool,
    /// None is legacy R3; false means installation or Qi extension is unfinished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    install_completed: Option<bool>,
    entries: Vec<Entry>,
    /// R5 decision for the claude-qb main conversation (design 4.2). None is a
    /// pre-R5 install, or a journal re-saved by a program that predates R5.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    claude_main_cache_ttl: Option<MainCacheTtl>,
}

// Public build: wiring journals are schema 3 only.
fn save_manifest(paths: &CutoverPaths, m: &Manifest) -> Result<()> {
    let saved = atomic_json(&paths.journal(), m);
    saved.map_err(|error| {
        if journal_leased(&paths.journal()) {
            anyhow::anyhow!(JOURNAL_LEASED)
        } else {
            error
        }
    })
}

/// True when another handle on the journal does not share deletion, so the
/// atomic replace cannot succeed. A read-only lease is one such handle.
fn journal_leased(journal: &Path) -> bool {
    use windows::Win32::Storage::FileSystem::{
        DELETE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    const ERROR_SHARING_VIOLATION: i32 = 32;
    OpenOptions::new()
        .access_mode(DELETE.0)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0)
        .open(journal)
        .is_err_and(|e| e.raw_os_error() == Some(ERROR_SHARING_VIOLATION))
}

/// Refuse an apply that must rewrite the journal before it changes anything.
fn ensure_journal_unleased(paths: &CutoverPaths) -> Result<()> {
    anyhow::ensure!(!journal_leased(&paths.journal()), JOURNAL_LEASED);
    Ok(())
}
fn load_manifest(paths: &CutoverPaths) -> Result<Manifest> {
    load_manifest_at(&paths.journal())
}
fn load_manifest_at(journal: &Path) -> Result<Manifest> {
    serde_json::from_slice(&fs::read(journal)?)
        .map_err(|_| anyhow::anyhow!("dedicated journal 형식이 올바르지 않습니다"))
}

// Windows handles are opened with OPEN_REPARSE_POINT: never fingerprint a
// junction target when deciding whether its directory entry belongs to us.
#[repr(C)]
#[derive(Default)]
struct FileInfo {
    attributes: u32,
    creation: [u32; 2],
    access: [u32; 2],
    write: [u32; 2],
    volume: u32,
    size_high: u32,
    size_low: u32,
    links: u32,
    index_high: u32,
    index_low: u32,
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetFileInformationByHandle(handle: *mut std::ffi::c_void, info: *mut FileInfo) -> i32;
    fn MoveFileExW(existing: *const u16, destination: *const u16, flags: u32) -> i32;
    fn DeviceIoControl(
        handle: *mut std::ffi::c_void,
        code: u32,
        input: *const u8,
        input_size: u32,
        output: *mut u8,
        output_size: u32,
        returned: *mut u32,
        overlapped: *mut std::ffi::c_void,
    ) -> i32;
}
fn identity(path: &Path) -> Result<Identity> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(0x02200000)
        .open(path)?;
    let mut info = FileInfo::default();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(Identity {
        volume: info.volume,
        index: (u64::from(info.index_high) << 32) | u64::from(info.index_low),
    })
}
fn reparse(path: &Path) -> Result<bool> {
    use std::os::windows::fs::MetadataExt;
    Ok(fs::symlink_metadata(path)?.file_attributes() & 0x400 != 0)
}
fn ancestors_safe(path: &Path) -> Result<()> {
    for parent in path.ancestors().skip(1) {
        match fs::symlink_metadata(parent) {
            Ok(m) if !m.is_dir() || reparse(parent)? => {
                bail!("상위 경로가 일반 디렉터리가 아닙니다: {}", parent.display())
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}
fn exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}
fn junction(path: &Path, target: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    // Caller has journaled and exclusively created the empty directory.
    // Shared sources are read-only targets and may themselves be junctions.
    // Keep the logical source path, matching the builder's mklink /J pattern.
    if !target.is_absolute() || !target.is_dir() {
        bail!("공유 디렉터리 원본이 올바르지 않습니다");
    }
    let printed = target
        .to_string_lossy()
        .trim_start_matches("\\\\?\\")
        .to_owned();
    if printed.starts_with("UNC\\") || printed.starts_with("\\\\") {
        bail!("UNC 공유 경로는 지원하지 않습니다");
    }
    let substitute = format!("\\??\\{printed}");
    let sub: Vec<u16> = std::ffi::OsStr::new(&substitute).encode_wide().collect();
    let print: Vec<u16> = std::ffi::OsStr::new(&printed).encode_wide().collect();
    let mut data = Vec::new();
    let path_bytes = (sub.len() + print.len() + 2) * 2;
    data.extend_from_slice(&0xA0000003u32.to_le_bytes());
    data.extend_from_slice(&u16::try_from(8 + path_bytes)?.to_le_bytes());
    data.extend_from_slice(&0u16.to_le_bytes());
    for n in [0, sub.len() * 2, (sub.len() + 1) * 2, print.len() * 2] {
        data.extend_from_slice(&u16::try_from(n)?.to_le_bytes());
    }
    for word in sub.into_iter().chain([0]).chain(print).chain([0]) {
        data.extend_from_slice(&word.to_le_bytes());
    }
    let file = OpenOptions::new()
        .write(true)
        .custom_flags(0x02200000)
        .open(path)?;
    let mut returned = 0;
    if unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            0x000900A4,
            data.as_ptr(),
            data.len() as u32,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}
fn target_same(a: &Path, b: &Path) -> bool {
    let normalize = |p: &Path| {
        p.to_string_lossy()
            .trim_start_matches("\\\\?\\")
            .replace('/', "\\")
            .to_lowercase()
    };
    normalize(a) == normalize(b)
}
fn descriptor(kind: &Kind, target: Option<&Path>) -> String {
    hash_bytes(format!("{kind:?}:{}", target.map(normal_path).unwrap_or_default()).as_bytes())
}
fn new_entry(
    path: PathBuf,
    kind: Kind,
    target: Option<PathBuf>,
    bytes: Option<&[u8]>,
    apply: bool,
) -> Result<Entry> {
    Ok(Entry {
        hash: bytes
            .map(hash_bytes)
            .unwrap_or_else(|| descriptor(&kind, target.as_deref())),
        pending: None,
        abandoned: Vec::new(),
        path,
        kind,
        target,
        identity: None,
        pending_identity: None,
        payload: if apply {
            bytes.map(protect).transpose()?
        } else {
            None
        },
        image_base: None,
        done: false,
        removed: false,
        original: None,
        upgrade: None,
    })
}
fn add_dirs(entries: &mut Vec<Entry>, path: &Path, apply: bool) -> Result<()> {
    if exists(path)? {
        ancestors_safe(&path.join("probe"))?;
        return Ok(());
    }
    if entries.iter().any(|e| e.path == path) {
        return Ok(());
    }
    let parent = path.parent().context("전용 홈 부모 경로가 없습니다")?;
    add_dirs(entries, parent, apply)?;
    entries.push(new_entry(
        path.to_path_buf(),
        Kind::Directory,
        None,
        None,
        apply,
    )?);
    Ok(())
}

fn validate_manifest(paths: &CutoverPaths, m: &Manifest) -> Result<()> {
    if m.mode == CodexMode::None && m.claude_mode == ClaudeMode::None {
        bail!("Codex와 Claude를 모두 연결 안 함으로 선택할 수 없습니다");
    }
    if m.schema != 3
        || m.home != paths.codex_qb_home
        || m.npm != paths.npm_dir
        || m.claude != paths.claude_settings
        || (m.mode == CodexMode::Default && m.claude_mode == ClaudeMode::Default)
    {
        bail!("wiring journal의 경로/모드가 현재 홈과 일치하지 않습니다");
    }
    if let Some(program) = &m.codex_command {
        anyhow::ensure!(
            m.mode == CodexMode::Dedicated
                && safe_command_path(program)
                && paths.official_codex().as_ref() == Some(program),
            "Codex 실행 경로를 확인하세요"
        );
    }
    image_home::validate_metadata(m)?;
    account_alias::validate_records(m.mode, &m.npm, &m.account_aliases, &m.entries)?;
    anyhow::ensure!(
        !m.alias_install_pending
            || (!m.image_install_pending
                && m.install_completed == Some(false)
                && !m.account_aliases.is_empty()),
        "invalid alias extension state"
    );
    let mut tasks = std::collections::HashSet::new();
    for task in &m.tasks {
        if !matches!(
            task.name.as_str(),
            "cliproxyapi-proxy" | "cliproxyapi-quota-watch"
        ) || !tasks.insert(task.name.as_str())
            || task.after_enabled
        {
            bail!("journal의 CPA 예약 작업 범위/상태가 올바르지 않습니다");
        }
    }
    let ch = claude_home(paths)?;
    if m.claude_mode == ClaudeMode::Dedicated {
        let command = m
            .command
            .as_ref()
            .context("Claude 실행 파일 journal이 없습니다")?;
        if !safe_command_path(&command.path) {
            bail!("Claude 실행 파일 journal 경로가 올바르지 않습니다");
        }
    } else if m.command.is_some() {
        bail!("Claude 실행 파일 journal 모드가 다릅니다");
    }
    let mut seen = std::collections::HashSet::new();
    let mut scratch_seen = std::collections::HashSet::new();
    for e in &m.entries {
        if e.pending.as_ref().is_some_and(|p| {
            !(scratch_scoped(e, p)
                || (e.kind == Kind::File && *p == e.path.with_extension("qb-pending")))
        }) || (e.kind == Kind::Hardlink && e.pending.is_some())
            || e.abandoned.iter().any(|p| !scratch_scoped(e, p))
            || e.pending
                .iter()
                .chain(&e.abandoned)
                .any(|p| !scratch_seen.insert(p.clone()))
        {
            bail!("journal 임시 경로가 올바르지 않습니다");
        }
        let allowed_claude = m.claude_mode == ClaudeMode::Dedicated
            && (e.path == ch
                || e.path == ch.join("settings.json")
                || e.path == m.npm.join("claude-qb.cmd"));
        let allowed_existing = m.mode == CodexMode::Default
            && e.original.is_some()
            && (e.path == paths.codex_config
                || e.path == paths.codex_auth
                || paths
                    .codex_session_auth
                    .iter()
                    .any(|p| *p == e.path && !normal_path(p).contains("\\.codex-acct\\"))
                || paths.session_homes_file.as_ref() == Some(&e.path));
        if e.original.is_some() && (!allowed_existing || e.kind != Kind::File || e.target.is_some())
        {
            bail!("journal의 기존 파일 범위가 올바르지 않습니다");
        }
        let allowed_home = m.mode == CodexMode::Dedicated
            && (e.path == m.home
                || e.path == m.home.join("log")
                || ["config.toml", "auth.json", "AGENTS.md", "hooks.json"]
                    .iter()
                    .any(|n| e.path == m.home.join(n))
                || SHARED.iter().any(|n| e.path == m.home.join(n)));
        let allowed_image = image_home::allowed(m, &e.path);
        let allowed_parent = m.mode == CodexMode::Dedicated
            && e.kind == Kind::Directory
            && m.home.parent() == Some(e.path.as_path());
        if !e.path.is_absolute()
            || e.path
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
            || !(allowed_existing
                || allowed_claude
                || allowed_home
                || allowed_image
                || account_alias::allowed(&m.npm, &m.account_aliases, &e.path)
                || allowed_parent
                || (m.mode == CodexMode::Dedicated && e.path == m.npm.join("codex-qb.cmd")))
            || !seen.insert(e.path.clone())
        {
            bail!("journal에 허용되지 않은 생성 경로가 있습니다");
        }
        if m.mode == CodexMode::None && !allowed_claude {
            bail!("none journal에 Codex 생성 경로가 있습니다");
        }
        let expected_kind = if e.path == ch
            || e.path == m.home
            || e.path == m.home.join("log")
            || allowed_parent
            || m.image_home
                .as_ref()
                .is_some_and(|h| e.path == *h || e.path == h.join("log"))
        {
            Kind::Directory
        } else if SHARED.iter().any(|name| {
            e.path == m.home.join(name)
                || m.image_home
                    .as_ref()
                    .is_some_and(|h| e.path == h.join(name))
        }) {
            Kind::Junction
        } else if ["AGENTS.md", "hooks.json"].iter().any(|name| {
            e.path == m.home.join(name)
                || m.image_home
                    .as_ref()
                    .is_some_and(|h| e.path == h.join(name))
        }) {
            Kind::Hardlink
        } else {
            Kind::File
        };
        if e.kind != expected_kind {
            bail!("journal 경로의 파일 종류가 올바르지 않습니다");
        }
        if let Some(u) = &e.upgrade
            && (!upgrade_path(m, &e.path)?
                || e.kind != Kind::File
                || !e.done
                || e.removed
                || e.original.is_some()
                || e.identity.as_ref() != Some(&u.old_identity)
                || u.hash != hash_bytes(&unprotect(&u.payload)?))
        {
            bail!("업그레이드 journal 범위/내용이 올바르지 않습니다");
        }
        if let Some(base) = &e.image_base {
            if e.kind != Kind::File
                || m.image_home
                    .as_ref()
                    .is_none_or(|h| e.path != h.join("config.toml"))
            {
                bail!("Qi 기준 config journal 범위가 올바르지 않습니다");
            }
            // Cross-check connection semantics after Q's key/port diagnostics.
            // Manifest validation still requires readable protected baseline bytes.
            unprotect(base)?;
        }
        ancestors_safe(&e.path)?;
        if e.kind == Kind::Junction || e.kind == Kind::Hardlink {
            let source = paths
                .codex_config
                .parent()
                .context("Codex 원본 홈이 없습니다")?
                .join(e.path.file_name().context("링크 이름이 없습니다")?);
            if e.target.as_ref() != Some(&source) {
                bail!("journal 링크 대상이 원본과 일치하지 않습니다");
            }
        }
    }
    if m.claude_mode == ClaudeMode::Default {
        ancestors_safe(&paths.claude_settings)?;
        if reparse(&paths.claude_settings)? || !paths.claude_settings.is_file() {
            bail!("Claude 설정이 일반 파일이 아닙니다");
        }
    }
    ancestors_safe(&paths.journal())?;
    if exists(&paths.journal())? && reparse(&paths.journal())? {
        bail!("journal이 일반 파일이 아닙니다");
    }
    Ok(())
}

fn matches_entry(e: &Entry, force: bool) -> Result<bool> {
    use std::os::windows::fs::MetadataExt;
    let meta = fs::symlink_metadata(&e.path)?;
    let same_identity = e
        .identity
        .as_ref()
        .or(e.pending_identity.as_ref())
        .is_some_and(|expected| identity(&e.path).ok().as_ref() == Some(expected));
    // Force applies only to the same owned object, never a substituted file,
    // reparse point, directory or hardlink relationship.
    match e.kind {
        Kind::Directory => Ok(meta.is_dir()
            && !reparse(&e.path)?
            && same_identity
            && e.hash == descriptor(&e.kind, None)),
        // symlink_metadata does not classify a mount-point reparse entry as
        // a regular directory. Check its native directory attribute without
        // following the target (which may itself be a junction).
        Kind::Junction => Ok(meta.file_attributes() & 0x10 != 0
            && reparse(&e.path)?
            && same_identity
            && e.target.as_deref().is_some_and(|target| {
                fs::read_link(&e.path)
                    .ok()
                    .is_some_and(|actual| target_same(&actual, target))
            })
            && e.hash == descriptor(&e.kind, e.target.as_deref())),
        Kind::File => Ok(meta.is_file()
            && !reparse(&e.path)?
            && e.identity
                .as_ref()
                .or(e.pending_identity.as_ref())
                .is_some_and(|expected| identity(&e.path).ok().as_ref() == Some(expected))
            && (force || hash_file(&e.path)? == e.hash)),
        Kind::Hardlink => Ok(meta.is_file()
            && !reparse(&e.path)?
            && same_identity
            && e.target
                .as_deref()
                .is_some_and(|target| identity(target).ok().as_ref() == e.identity.as_ref())
            && (hash_file(&e.path)? == e.hash || force)),
    }
}

fn pending_path(e: &Entry) -> PathBuf {
    e.pending
        .clone()
        .unwrap_or_else(|| e.path.with_extension("qb-pending"))
}

fn scratch_scoped(e: &Entry, path: &Path) -> bool {
    if e.kind == Kind::Hardlink || path.parent() != e.path.parent() {
        return false;
    }
    let Some(name) = e.path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let prefix = format!(".qb-scratch-{name}-");
    let Some(suffix) = path
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix(&prefix))
    else {
        return false;
    };
    let parts = suffix.split('-').collect::<Vec<_>>();
    parts.len() == 3
        && parts
            .iter()
            .all(|s| !s.is_empty() && s.len() <= 39 && s.bytes().all(|b| b.is_ascii_digit()))
}

fn fresh_scratch(e: &Entry) -> Result<PathBuf> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let nonce = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let name = e
        .path
        .file_name()
        .and_then(|n| n.to_str())
        .context("scratch 이름이 올바르지 않습니다")?;
    Ok(e.path.with_file_name(format!(
        ".qb-scratch-{name}-{}-{time}-{nonce}",
        std::process::id()
    )))
}

#[cfg(test)]
thread_local! {
    static INTERRUPT: std::cell::RefCell<Option<(PathBuf, &'static str)>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
thread_local! {
    /// Runs once just before the standalone launcher recheck (tests only).
    static BEFORE_STANDALONE_RECORD: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
}

#[cfg(test)]
fn interrupt(path: &Path, stage: &str) -> Result<()> {
    INTERRUPT.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.as_ref().is_some_and(|(p, s)| p == path && *s == stage) {
            *slot = None;
            bail!("synthetic creation interruption");
        }
        Ok(())
    })
}

fn pending_matches(e: &Entry, force: bool) -> Result<bool> {
    let tmp = pending_path(e);
    if !fs::symlink_metadata(&tmp)?.is_file() || reparse(&tmp)? {
        return Ok(false);
    }
    let same = e
        .pending_identity
        .as_ref()
        .is_some_and(|id| identity(&tmp).ok().as_ref() == Some(id));
    Ok(same && (force || hash_file(&tmp)? == e.hash))
}

/// Journal intent, exclusively create a sibling, then journal its identity.
/// A crash before the second journal write leaves an unproven sibling only.
fn prepare_scratch(paths: &CutoverPaths, m: &mut Manifest, i: usize) -> Result<()> {
    loop {
        if let Some(tmp) = m.entries[i].pending.clone() {
            if exists(&tmp)? {
                if m.entries[i].pending_identity.is_some() {
                    return Ok(()); // Caller checks identity, type and contents before using it.
                }
                if !scratch_scoped(&m.entries[i], &tmp) {
                    bail!("기존 임시 파일의 identity가 없습니다");
                }
                m.entries[i].abandoned.push(tmp);
            } else if m.entries[i].pending_identity.is_some() {
                bail!("기록된 임시 경로가 사라졌습니다");
            }
        }
        m.entries[i].pending = Some(fresh_scratch(&m.entries[i])?);
        m.entries[i].pending_identity = None;
        save_manifest(paths, m)?;
        let tmp = pending_path(&m.entries[i]);
        let result = if m.entries[i].kind == Kind::File {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)
                .map(|_| ())
        } else {
            qb_core::ensure_private_dir_all(tmp.parent().context("scratch parent")?)?;
            qb_core::create_private_directory_new(&tmp)
        };
        match result {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
        #[cfg(test)]
        interrupt(&m.entries[i].path, "after-create")?;
        m.entries[i].pending_identity = Some(identity(&tmp)?);
        save_manifest(paths, m)?;
        return Ok(());
    }
}

fn restrict_claude_directory(path: &Path) -> anyhow::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{
        Win32::{
            Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree},
            Security::{
                Authorization::{
                    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                    SDDL_REVISION_1,
                },
                DACL_SECURITY_INFORMATION, GetTokenInformation,
                PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SetFileSecurityW,
                TOKEN_QUERY, TOKEN_USER, TokenUser,
            },
            System::Threading::{GetCurrentProcess, OpenProcessToken},
        },
        core::{PCWSTR, PWSTR},
    };
    struct Token(HANDLE);
    impl Drop for Token {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
    struct Allocation(HLOCAL);
    impl Drop for Allocation {
        fn drop(&mut self) {
            unsafe {
                let _ = LocalFree(Some(self.0));
            }
        }
    }
    #[cfg(test)]
    interrupt(path, "before-acl")?;
    // 토큰 버퍼는 TOKEN_USER 정렬을 보장하고 모든 Windows 할당은 RAII로 해제한다.
    unsafe {
        let mut handle = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut handle)?;
        let token = Token(handle);
        let mut size = 0;
        let _ = GetTokenInformation(token.0, TokenUser, None, 0, &mut size);
        anyhow::ensure!(size > 0, "cannot determine current user token size");
        let mut buffer = vec![0usize; (size as usize).div_ceil(std::mem::size_of::<usize>())];
        GetTokenInformation(
            token.0,
            TokenUser,
            Some(buffer.as_mut_ptr().cast()),
            size,
            &mut size,
        )?;
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        let mut sid = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut sid)?;
        let _sid_allocation = Allocation(HLOCAL(sid.0.cast()));
        let sddl = format!("D:P(A;OICI;FA;;;{})", sid.to_string()?);
        let sddl: Vec<u16> = sddl.encode_utf16().chain(Some(0)).collect();
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )?;
        let _descriptor_allocation = Allocation(HLOCAL(descriptor.0));
        let path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        SetFileSecurityW(
            PCWSTR(path.as_ptr()),
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            descriptor,
        )
        .ok()?;
    }
    Ok(())
}

fn install_directory(paths: &CutoverPaths, m: &mut Manifest, i: usize) -> Result<()> {
    prepare_scratch(paths, m, i)?;
    let e = &m.entries[i];
    let tmp = pending_path(e);
    ancestors_safe(&tmp)?;
    if e.pending_identity.as_ref() != Some(&identity(&tmp)?) {
        bail!("임시 디렉터리 identity가 다릅니다");
    }
    if reparse(&tmp)? {
        let mut scratch = e.clone();
        scratch.path = tmp.clone();
        scratch.identity = e.pending_identity.clone();
        if e.kind != Kind::Junction || !matches_entry(&scratch, false)? {
            bail!("임시 링크가 변경되었습니다");
        }
    } else {
        if !tmp.is_dir() || fs::read_dir(&tmp)?.next().is_some() {
            bail!("임시 디렉터리가 변경되었습니다");
        }
        if e.kind == Kind::Junction {
            junction(&tmp, e.target.as_deref().context("링크 대상이 없습니다")?)?;
        }
    }
    if exists(&e.path)? {
        bail!("생성 경로 충돌: {}", e.path.display());
    }
    // No MOVEFILE_REPLACE_EXISTING: even a collision after the check is refused.
    // The source identity was made durable before this publication.
    if e.kind == Kind::Directory && e.path == claude_home(paths)? {
        restrict_claude_directory(&tmp).map_err(|_| {
            anyhow::anyhow!("Claude 전용 설정 디렉터리 접근 권한을 제한하지 못했습니다")
        })?;
    }
    publish_directory(&tmp, &e.path)?;
    #[cfg(test)]
    interrupt(&e.path, "after-publish")?;
    Ok(())
}

fn publish_directory(source: &Path, destination: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    let source = source
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect::<Vec<_>>();
    let destination = destination
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect::<Vec<_>>();
    if unsafe { MoveFileExW(source.as_ptr(), destination.as_ptr(), 0) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

fn install_file(paths: &CutoverPaths, m: &mut Manifest, i: usize) -> Result<()> {
    let e = &m.entries[i];
    if e.path == claude_home(paths)?.join("settings.json") {
        let home = claude_home(paths)?;
        let directory = m
            .entries
            .iter()
            .find(|e| e.path == home)
            .context("Claude 홈 journal이 없습니다")?;
        if !matches_entry(directory, false)? {
            bail!("Claude 홈 identity가 다릅니다");
        }
        restrict_claude_directory(&home).map_err(|_| {
            anyhow::anyhow!("Claude 전용 설정 디렉터리 접근 권한을 제한하지 못했습니다")
        })?;
    }
    let bytes = unprotect(e.payload.as_deref().context("파일 payload가 없습니다")?)?;
    if hash_bytes(&bytes) != e.hash {
        bail!("journal payload hash가 다릅니다");
    }
    prepare_scratch(paths, m, i)?;
    let e = &m.entries[i];
    let tmp = pending_path(e);
    if !pending_matches(e, true)? {
        bail!("임시 파일이 변경되었습니다: {}", tmp.display());
    }
    if !pending_matches(e, false)? {
        let mut f = OpenOptions::new().write(true).truncate(true).open(&tmp)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
    }
    // Exclusive, atomic publication. The manifest contains this sibling's
    // intent/hash before it exists; recovery checks its identity and bytes.
    fs::hard_link(&tmp, &m.entries[i].path)?;
    #[cfg(test)]
    interrupt(&m.entries[i].path, "after-publish")?;
    fs::remove_file(&tmp)?;
    Ok(())
}

fn install_existing(paths: &CutoverPaths, m: &mut Manifest, i: usize) -> Result<()> {
    if matches_entry(&m.entries[i], false)? {
        return Ok(());
    }
    let e = &m.entries[i];
    let before = e
        .original
        .as_ref()
        .context("기존 파일 journal이 없습니다")?;
    if reparse(&e.path)?
        || identity(&e.path)? != before.identity
        || hash_file(&e.path)? != before.hash
    {
        bail!("기존 Codex 파일이 변경되었습니다");
    }
    prepare_scratch(paths, m, i)?;
    let e = &m.entries[i];
    if !pending_matches(e, true)? {
        bail!("기존 파일 임시 identity가 다릅니다");
    }
    let bytes = unprotect(e.payload.as_deref().context("payload가 없습니다")?)?;
    if hash_bytes(&bytes) != e.hash {
        bail!("journal payload hash가 다릅니다");
    }
    let mut file = OpenOptions::new()
        .write(true)
        .access_mode(0x40000000 | 0x00010000)
        .open(pending_path(e))?;
    file.set_len(0)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    let before = e.original.as_ref().unwrap();
    if identity(&e.path)? != before.identity || hash_file(&e.path)? != before.hash {
        bail!("기존 Codex 파일이 변경되었습니다");
    }
    replace_owned_scratch(&file, &e.path)?;
    #[cfg(test)]
    interrupt(&e.path, "after-publish")?;
    Ok(())
}
fn restore_existing_text(paths: &CutoverPaths, e: &Entry) -> Result<Vec<u8>> {
    let original = unprotect(&e.original.as_ref().context("원본이 없습니다")?.payload)?;
    if e.path == paths.codex_config {
        let text = std::str::from_utf8(strip_utf8_bom(&original))?.parse::<DocumentMut>()?;
        let mut current = read_text(&e.path)?.parse::<DocumentMut>()?;
        for key in ["openai_base_url", "model_catalog_json"] {
            restore_toml(&mut current, key, &original_toml(text.get(key)));
        }
        let providers = text
            .get("model_providers")
            .and_then(toml_edit::Item::as_table_like);
        if let Some(providers) = providers {
            for (name, old) in providers.iter() {
                if !old
                    .get("base_url")
                    .and_then(toml_edit::Item::as_str)
                    .is_some_and(is_cpa_url)
                {
                    continue;
                }
                if let Some(table) = current
                    .get_mut("model_providers")
                    .and_then(|v| v.get_mut(name))
                    .and_then(toml_edit::Item::as_table_like_mut)
                {
                    for key in ["base_url", "model_catalog_url", "experimental_bearer_token"] {
                        restore_toml_in_table(table, key, &original_toml(old.get(key)));
                    }
                }
            }
        }
        preserved_bytes(&e.path, current.to_string().as_bytes())
    } else if e.path == paths.codex_auth || paths.codex_session_auth.contains(&e.path) {
        let text = restore_codex_auth_text(&original, &read_text(&e.path)?)?;
        preserved_bytes(&e.path, text.as_bytes())
    } else {
        bail!("변경된 세션 홈 매핑은 보존합니다");
    }
}
/// Restore only owned root members; nested values and unrelated text survive force.
fn restore_codex_auth_text(original: &[u8], current: &str) -> Result<String> {
    let invalid = || anyhow::anyhow!("Codex auth 복구 형식이 올바르지 않습니다");
    let before: Value = serde_json::from_slice(strip_utf8_bom(original)).map_err(|_| invalid())?;
    let mut expected: Value = serde_json::from_str(current).map_err(|_| invalid())?;
    let root = expected.as_object_mut().ok_or_else(invalid)?;
    let mut text = current.to_owned();
    for key in ["auth_mode", "OPENAI_API_KEY"] {
        let value = before.get(key);
        if let Some(value) = value {
            root.insert(key.into(), value.clone());
        } else {
            root.remove(key);
        }
        let start = text
            .bytes()
            .position(|byte| !byte.is_ascii_whitespace())
            .ok_or_else(invalid)?;
        let members = json_member_spans(&text[start..])
            .ok_or_else(invalid)?
            .into_iter()
            .map(|(key, member, value, end)| (key, member + start, value + start, end + start))
            .collect::<Vec<_>>();
        if let Some((index, member)) = members
            .iter()
            .enumerate()
            .find(|(_, member)| member.0 == key)
        {
            if let Some(value) = value {
                text.replace_range(member.2..member.3, &serde_json::to_string(value)?);
            } else {
                let range = if index + 1 < members.len() {
                    let comma = text[member.3..members[index + 1].1]
                        .find(',')
                        .ok_or_else(invalid)?
                        + member.3;
                    member.1..comma + 1
                } else if index > 0 {
                    let comma = text[members[index - 1].3..member.1]
                        .rfind(',')
                        .ok_or_else(invalid)?
                        + members[index - 1].3;
                    comma..member.3
                } else {
                    member.1..member.3
                };
                text.replace_range(range, "");
            }
        } else if let Some(value) = value {
            let position = members
                .last()
                .map(|member| member.3)
                .or_else(|| text.find('{').map(|position| position + 1))
                .ok_or_else(invalid)?;
            text.insert_str(
                position,
                &format!(
                    "{}{}:{}",
                    if members.is_empty() { "" } else { "," },
                    serde_json::to_string(key)?,
                    serde_json::to_string(value)?
                ),
            );
        }
    }
    let actual: Value = serde_json::from_str(&text).map_err(|_| invalid())?;
    if actual != expected {
        return Err(invalid());
    }
    Ok(text)
}
fn existing_entry(path: PathBuf, after: &[u8], apply: bool) -> Result<Entry> {
    ancestors_safe(&path)?;
    if reparse(&path)? || !path.is_file() {
        bail!("기존 Codex 파일이 일반 파일이 아닙니다");
    }
    let mut e = new_entry(path.clone(), Kind::File, None, Some(after), apply)?;
    e.original = Some(ExistingFile {
        hash: hash_file(&path)?,
        identity: identity(&path)?,
        payload: if apply {
            protect(&fs::read(&path)?)?
        } else {
            String::new()
        },
        restoring: false,
    });
    Ok(e)
}

fn install_entries(paths: &CutoverPaths, m: &mut Manifest, start: usize) -> Result<()> {
    let end = m.entries.len();
    install_entry_range(paths, m, start, end)
}

fn install_entry_range(
    paths: &CutoverPaths,
    m: &mut Manifest,
    start: usize,
    end: usize,
) -> Result<()> {
    validate_manifest(paths, m)?;
    for i in start..end {
        let e = &m.entries[i];
        if (m.image_install_pending && !image_home::allowed(m, &e.path))
            || (m.alias_install_pending
                && !account_alias::allowed(&m.npm, &m.account_aliases, &e.path))
        {
            continue;
        }
        if e.removed {
            bail!("부분 해제 journal입니다. unwire를 먼저 완료하세요");
        }
        if e.original.is_some() {
            if e.original.as_ref().is_some_and(|o| o.restoring) {
                bail!("부분 해제 journal입니다. unwire를 먼저 완료하세요");
            }
            install_existing(paths, m, i)?;
        } else if exists(&e.path)? {
            // Recover the precise file installed before its completion write.
            // Only completed shared hardlinks tolerate content edits; their
            // journal identity and source relationship must still match.
            if e.kind == Kind::Junction
                && !reparse(&e.path)?
                && e.path.is_dir()
                && e.identity.as_ref() == Some(&identity(&e.path)?)
                && fs::read_dir(&e.path)?.next().is_none()
            {
                junction(
                    &e.path,
                    e.target.as_deref().context("링크 대상이 없습니다")?,
                )?;
            } else if !matches_entry(e, e.done && e.kind == Kind::Hardlink)? {
                bail!("생성 경로 충돌 또는 변경: {}", e.path.display());
            }
        } else {
            if e.done {
                bail!("생성한 경로가 사라졌습니다: {}", e.path.display());
            }
            match e.kind {
                Kind::Directory | Kind::Junction => install_directory(paths, m, i)?,
                Kind::File => install_file(paths, m, i)?,
                Kind::Hardlink => {
                    let target = e.target.as_ref().context("링크 대상이 없습니다")?;
                    ancestors_safe(target)?;
                    if reparse(target)? || identity(target).ok().as_ref() != e.identity.as_ref() {
                        bail!("공유 파일 원본 identity가 변경되었습니다");
                    }
                    fs::hard_link(target, &e.path)?;
                    if !matches_entry(e, false)? {
                        bail!("생성한 hardlink가 원본과 다릅니다");
                    }
                }
            }
        }
        m.entries[i].identity = Some(identity(&m.entries[i].path)?);
        m.entries[i].done = true;
        save_manifest(paths, m)?;
        if m.entries[i].kind == Kind::File
            && m.entries[i].pending.is_some()
            && exists(&pending_path(&m.entries[i]))?
        {
            if !pending_matches(&m.entries[i], false)? {
                bail!("임시 파일 identity가 다릅니다");
            }
            fs::remove_file(pending_path(&m.entries[i]))?;
        }
    }
    Ok(())
}

fn install(paths: &CutoverPaths, m: &mut Manifest) -> Result<()> {
    ensure_journal_unleased(paths)?;
    if m.alias_install_pending {
        return finish_alias_install(paths, m);
    }
    if m.image_install_pending {
        return finish_image_install(paths, m, 0);
    }
    install_entries(paths, m, 0)?;
    if m.claude_mode == ClaudeMode::Default {
        let current = hash_file(&m.claude)?;
        if current == m.claude_before {
            // Payload already preserves the source BOM/line endings. A second
            // preservation wrapper would prepend another BOM.
            atomic_bytes(&m.claude, &unprotect(&m.claude_payload)?)?;
            m.claude_identity = Some(identity(&m.claude)?);
            save_manifest(paths, m)?;
        } else if current != m.claude_after {
            bail!("Claude 설정이 변경되어 적용을 중단했습니다");
        }
    }
    // A completed journal can still need file-boundary recovery. Its optional
    // actions already finished; recovering files must not apply them again.
    if m.install_completed != Some(true) {
        if let Some(action) = &m.autostart {
            set_autostart(action)?;
        }
        disable_cpa_tasks(&m.tasks)?;
    }
    m.install_completed = Some(true);
    save_manifest(paths, m)?;
    Ok(())
}

// Publish aliases after Qi and title upgrades, without replaying optional actions.
fn finish_alias_install(paths: &CutoverPaths, m: &mut Manifest) -> Result<()> {
    validate_manifest(paths, m)?;
    ensure_journal_unleased(paths)?;
    account_alias::preflight_saved(m, false)?;
    for e in m
        .entries
        .iter()
        .filter(|e| !account_alias::allowed(&m.npm, &m.account_aliases, &e.path))
    {
        anyhow::ensure!(
            e.done && !e.removed && e.upgrade.is_none(),
            "alias extension requires completed installation"
        );
        let mut observed = e.clone();
        if e.path == m.home.join("config.toml")
            || m.image_home
                .as_ref()
                .is_some_and(|h| e.path == h.join("config.toml"))
        {
            ancestors_safe(&e.path)?;
            observed.identity = Some(identity(&e.path)?);
            let bytes = fs::read(&e.path)?;
            validate_upgrade_connection(m, e, &bytes)?;
            observed.hash = hash_bytes(&bytes);
        }
        anyhow::ensure!(
            matches_entry(&observed, e.kind == Kind::Hardlink)?,
            "original path changed during alias extension"
        );
    }
    if m.claude_mode == ClaudeMode::Default && hash_file(&m.claude)? != m.claude_after {
        bail!("Claude 설정이 변경되어 적용을 중단했습니다");
    }
    install_entries(paths, m, 0)?;
    m.alias_install_pending = false;
    m.install_completed = Some(true);
    save_manifest(paths, m)?;
    Ok(())
}

fn finish_image_install(paths: &CutoverPaths, m: &mut Manifest, start: usize) -> Result<()> {
    validate_manifest(paths, m)?;
    ensure_journal_unleased(paths)?;
    for e in m
        .entries
        .iter()
        .filter(|e| !image_home::allowed(m, &e.path))
    {
        if !e.done || e.removed || e.upgrade.is_some() {
            bail!("Qi 확장 전 원본 설치가 완료되지 않았습니다");
        }
        let mut observed = e.clone();
        if e.path == m.home.join("config.toml") {
            ancestors_safe(&e.path)?;
            observed.identity = Some(identity(&e.path)?);
            let bytes = fs::read(&e.path)?;
            validate_upgrade_connection(m, e, &bytes)?;
            // Read-only observation does not grant unwire deletion ownership.
            observed.hash = hash_bytes(&bytes);
        }
        if !matches_entry(&observed, e.kind == Kind::Hardlink)? {
            bail!("Qi 확장 중 원본 경로가 변경되었습니다");
        }
    }
    if m.claude_mode == ClaudeMode::Default && hash_file(&m.claude)? != m.claude_after {
        bail!("Claude 설정이 변경되어 적용을 중단했습니다");
    }
    install_entries(paths, m, start)?;
    m.image_install_pending = false;
    m.install_completed = Some(true);
    save_manifest(paths, m)?;
    Ok(())
}

fn scratch_warnings(m: &Manifest) -> Vec<String> {
    m.entries
        .iter()
        .flat_map(|e| &e.abandoned)
        .map(|p| {
            format!(
                "identity가 기록되지 않은 임시 경로를 보존합니다: {}",
                p.display()
            )
        })
        .collect()
}

fn strip_utf8_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)
}

// R3.2: only the four dedicated title surfaces; never auth/default homes.
fn upgrade_path(m: &Manifest, path: &Path) -> Result<bool> {
    let ch = m
        .home
        .parent()
        .and_then(Path::parent)
        .context("사용자 홈 경로가 없습니다")?
        .join(".claude-qb");
    Ok((m.mode == CodexMode::Dedicated
        && (path == m.home.join("config.toml")
            || path == m.npm.join("codex-qb.cmd")
            || account_alias::allowed(&m.npm, &m.account_aliases, path)
            || m.image_home
                .as_ref()
                .is_some_and(|h| path == h.join("config.toml"))))
        || (m.claude_mode == ClaudeMode::Dedicated
            && (path == ch.join("settings.json") || path == m.npm.join("claude-qb.cmd"))))
}

fn completed_install(m: &Manifest) -> Result<bool> {
    // The terminal marker cannot override an unfinished object boundary,
    // including default Claude still at the exact journaled pre-install hash.
    if m.entries.iter().any(|e| !e.done || e.removed)
        || (m.claude_mode == ClaudeMode::Default
            && m.claude_before != m.claude_after
            && hash_file(&m.claude)? == m.claude_before)
    {
        return Ok(false);
    }
    if let Some(completed) = m.install_completed {
        return Ok(completed);
    }
    // Legacy R3 has no terminal marker. Incomplete file installs still resume.
    // All-done legacy journals must not replay optional actions, even if a crash
    // occurred just before those actions; R3 cannot distinguish that last window.
    Ok(m.entries.iter().all(|e| e.done && !e.removed)
        && (m.claude_mode != ClaudeMode::Default
            || hash_file(&m.claude)? != m.claude_before
            || m.claude_before == m.claude_after))
}

/// true = the exact staged new object is already at the destination.
fn upgrade_state(e: &Entry) -> Result<bool> {
    ancestors_safe(&e.path)?;
    let u = e.upgrade.as_ref().context("업그레이드 intent가 없습니다")?;
    let mut probe = e.clone();
    probe.identity = e.pending_identity.clone();
    probe.pending_identity = None;
    probe.hash = u.hash.clone();
    if matches_entry(&probe, false)? {
        return Ok(true);
    }
    probe.identity = Some(u.old_identity.clone());
    probe.hash = u.old_hash.clone();
    if matches_entry(&probe, false)? {
        return Ok(false);
    }
    bail!("업그레이드 파일 identity/내용이 변경되었습니다. journal을 보존합니다");
}

fn upgrade_directories(m: &Manifest) -> Result<()> {
    for e in &m.entries {
        if upgrade_path(m, &e.path)? {
            for parent in &m.entries {
                if parent.kind == Kind::Directory
                    && e.path.starts_with(&parent.path)
                    && !matches_entry(parent, false)?
                {
                    bail!("업그레이드 홈 identity가 다릅니다");
                }
            }
        }
    }
    Ok(())
}

fn resume_upgrade(paths: &CutoverPaths, m: &mut Manifest, i: usize) -> Result<()> {
    validate_manifest(paths, m)?;
    ensure_journal_unleased(paths)?;
    upgrade_directories(m)?;
    if !upgrade_state(&m.entries[i])? {
        #[cfg(test)]
        interrupt(&m.entries[i].path, "upgrade-before-scratch")?;
        prepare_scratch(paths, m, i)?;
        #[cfg(test)]
        interrupt(&m.entries[i].path, "upgrade-after-identity")?;
        let e = &m.entries[i];
        if !pending_matches(e, true)? {
            bail!("업그레이드 임시 파일 identity가 다릅니다");
        }
        let u = e.upgrade.as_ref().unwrap();
        let bytes = unprotect(&u.payload)?;
        if hash_bytes(&bytes) != u.hash {
            bail!("업그레이드 journal payload hash가 다릅니다");
        }
        let mut file = OpenOptions::new()
            .write(true)
            .access_mode(0x40000000 | 0x00010000)
            .custom_flags(0x00200000)
            .open(pending_path(e))?;
        // Bind writes and rename to the journaled scratch handle, not just path.
        let mut info = FileInfo::default();
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let held = Identity {
            volume: info.volume,
            index: (u64::from(info.index_high) << 32) | u64::from(info.index_low),
        };
        if e.pending_identity.as_ref() != Some(&held) || info.attributes & 0x410 != 0 {
            bail!("업그레이드 임시 파일 identity가 다릅니다");
        }
        file.set_len(0)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        #[cfg(test)]
        interrupt(&e.path, "upgrade-after-write")?;
        let mut staged = e.clone();
        staged.hash = u.hash.clone();
        if !pending_matches(&staged, false)? || upgrade_state(e)? {
            bail!("업그레이드 교체 대상이 변경되었습니다");
        }
        replace_owned_scratch(&file, &e.path)?;
        #[cfg(test)]
        interrupt(&e.path, "upgrade-after-replace")?;
    }
    if !upgrade_state(&m.entries[i])? {
        bail!("업그레이드 교체가 완료되지 않았습니다");
    }
    #[cfg(test)]
    interrupt(&m.entries[i].path, "upgrade-before-final-journal")?;
    let e = &mut m.entries[i];
    let u = e.upgrade.take().unwrap();
    e.hash = u.hash;
    e.payload = Some(u.payload);
    e.identity = e.pending_identity.take();
    e.pending = None;
    // e.original is deliberately untouched: it is the unwire backup anchor.
    save_manifest(paths, m)?;
    Ok(())
}

fn upgrade_completed(
    paths: &CutoverPaths,
    m: &mut Manifest,
    apply: bool,
    force: bool,
    command_update: Option<CommandRecord>,
    aliases: &[account_alias::Planned],
) -> Result<Report> {
    let mut stage = "upgrade-alias-preflight";
    let result = (|| -> Result<Report> {
        account_alias::preflight_saved(m, false)?;
        account_alias::preflight_new(aliases)?;
        stage = "upgrade-directories";
        upgrade_directories(m)?;
        // Title upgrades do not reinstall the other objects, but still enforce
        // their existing ownership/content boundaries before any upgrade write.
        for e in &m.entries {
            stage = match e.path.file_name().and_then(|s| s.to_str()) {
                Some("AGENTS.md") => "upgrade-shared-agents",
                Some("hooks.json") => "upgrade-shared-hooks",
                Some("auth.json") => "upgrade-auth",
                _ => "upgrade-owned-object",
            };
            // Shared instructions/hooks are editable user data. Only waive their
            // historical content hash: journal identity, normal-file type and the
            // exact source hardlink relationship must still match. No adoption or
            // write to either shared name occurs during a launcher/alias upgrade.
            let shared_content = e.kind == Kind::Hardlink;
            if !upgrade_path(m, &e.path)? && !matches_entry(e, shared_content)? {
                bail!("생성 경로 충돌 또는 변경: {}", e.path.display());
            }
        }
        stage = "upgrade-claude-settings";
        if m.claude_mode == ClaudeMode::Default && hash_file(&m.claude)? != m.claude_after {
            bail!("Claude 설정이 변경되어 적용을 중단했습니다");
        }
        let mut report = Report {
            summary: vec!["요약: 별도 홈 제목 설정 업그레이드를 확인합니다".into()],
            ..Report::default()
        };
        let mut plans: Vec<(Entry, Vec<u8>, Vec<u8>)> = Vec::new();
        let mut secrets = Vec::new();
        let mut publication_scratch = Vec::new();
        // R3 could journal done before unlinking its publication hardlink. Prove
        // every such leftover before any cleanup or title replacement, even force.
        stage = "upgrade-publication-scratch";
        for (i, e) in m.entries.iter().enumerate() {
            if e.kind == Kind::File
                && e.upgrade.is_none()
                && let Some(tmp) = &e.pending
                && exists(tmp)?
            {
                if e.identity.is_none()
                    || e.pending_identity != e.identity
                    || !matches_entry(e, false)?
                    || !pending_matches(e, false)?
                {
                    bail!("기존 임시 파일을 먼저 확인하세요");
                }
                publication_scratch.push(i);
                report
                    .warnings
                    .push(format!("게시 임시 파일을 정리합니다: {}", tmp.display()));
            }
        }
        // Set when codex-qb.cmd is the journaled launcher converted to the
        // official standalone shape; recorded only after every preflight passes.
        let mut standalone: Option<(PathBuf, Vec<u8>)> = None;
        // Preflight all candidates before mutation. No default source/key reads.
        for e in &m.entries {
            if !upgrade_path(m, &e.path)? {
                continue;
            }
            stage = "upgrade-file-preflight";
            let mut observed = e.clone();
            let merge_config = m.mode == CodexMode::Dedicated
                && (e.path == m.home.join("config.toml")
                    || m.image_home
                        .as_ref()
                        .is_some_and(|h| e.path == h.join("config.toml")))
                && e.identity.is_some();
            let mut probe = None;
            if e.upgrade.is_some() {
                upgrade_state(e)?;
            } else {
                ancestors_safe(&e.path)?;
                // Codex atomically rewrites its config when recording project trust.
                // Merge current content at this validated path; other files and
                // in-flight intents still require their exact journaled identities.
                if merge_config {
                    observed.identity = Some(identity(&e.path)?);
                }
                if !force && !merge_config {
                    probe = standalone_launcher(paths, m, e)?;
                }
                if !matches_entry(&observed, force || merge_config || probe.is_some())? {
                    bail!(
                        "전용 파일이 변경되었습니다. 같은 파일의 내용 변경만 --force로 허용할 수 있습니다"
                    );
                }
            }
            let before = fs::read(&e.path)?;
            if let Some((official, accepted)) = &probe {
                anyhow::ensure!(&before == accepted, "업그레이드 교체 대상이 변경되었습니다");
                standalone = Some((official.clone(), accepted.clone()));
            }
            if e.upgrade.is_none() {
                if !force && !merge_config && probe.is_none() && hash_bytes(&before) != e.hash {
                    bail!("업그레이드 교체 대상이 변경되었습니다");
                }
                observed.hash = hash_bytes(&before);
                if !matches_entry(&observed, false)? {
                    bail!("업그레이드 교체 대상이 변경되었습니다");
                }
            }
            stage = "upgrade-generate";
            let after = if let Some(u) = &e.upgrade {
                unprotect(&u.payload)?
            } else if m
                .image_home
                .as_ref()
                .is_some_and(|h| e.path == h.join("config.toml"))
            {
                stage = "image-q-plan";
                let (_, _, config) = plans
                    .iter()
                    .find(|(q, _, _)| q.path == m.home.join("config.toml"))
                    .context("Q config 업그레이드 계획이 없습니다")?;
                stage = "image-saved-config";
                let saved = unprotect(
                    e.image_base
                        .as_deref()
                        .or(e.payload.as_deref())
                        .context("Qi config 기준 payload가 없습니다")?,
                )?;
                stage = "image-generate";
                let generated = image_home::config_bytes(config, &m.home)?;
                if apply && saved != generated {
                    observed.image_base = Some(protect(&generated)?);
                }
                stage = "image-sync";
                image_home::sync_config(config, &before, &saved, &m.home)?
            } else if e.path == m.home.join("config.toml") {
                dedicated_codex_title_bytes(&before)?
            } else if e.path.file_name().is_some_and(|n| n == "settings.json") {
                dedicated_claude_title_bytes(&before)?
            } else if e.path == m.npm.join("codex-qb.cmd") {
                let command = probe.as_ref().map(|(official, _)| official.as_path());
                managed_launcher(paths, command.or(m.codex_command.as_deref()))?
            } else if let Some(bytes) =
                account_alias::upgrade_bytes(&m.npm, &m.account_aliases, &e.path)?
            {
                bytes
            } else {
                claude_launcher(
                    &m.command
                        .as_ref()
                        .context("Claude 실행 파일 journal이 없습니다")?
                        .path,
                )?
            };
            stage = "upgrade-connection-before";
            validate_upgrade_connection(m, e, &before)?;
            stage = "upgrade-connection-after";
            validate_upgrade_connection(m, e, &after)?;
            for bytes in [&before, &after] {
                if let Ok(doc) = std::str::from_utf8(strip_utf8_bom(bytes))
                    .unwrap_or("")
                    .parse::<DocumentMut>()
                {
                    toml_strings(doc.as_item(), &mut secrets);
                }
                if let Ok(json) = serde_json::from_slice::<Value>(strip_utf8_bom(bytes)) {
                    json_strings(&json, &mut secrets);
                }
            }
            plans.push((observed, before, after));
        }
        // Qi must derive from the very same observed Q snapshot used by the
        // upgrade, not a second source read that could race with native trust writes.
        stage = "image-addition-plan";
        let image_addition = if m.mode == CodexMode::Dedicated && m.image_home.is_none() {
            let (_, _, config) = plans
                .iter()
                .find(|(e, _, _)| e.path == m.home.join("config.toml"))
                .context("Q config 업그레이드 계획이 없습니다")?;
            Some(image_home::plan(paths, &m.entries, config, apply)?)
        } else {
            None
        };
        stage = "alias-entry-plan";
        let alias_entries = account_alias::entries_for_new(aliases, apply)?;
        // Known journal credentials are redacted wherever values recur in the diff.
        stage = "upgrade-diff-secrets";
        for e in &m.entries {
            if let Some(payload) = &e.payload {
                let bytes = unprotect(payload)?;
                if let Ok(json) = serde_json::from_slice::<Value>(strip_utf8_bom(&bytes)) {
                    json_strings(&json, &mut secrets);
                }
            }
        }
        // Even cleanup of a proven publication link, or resuming an already
        // staged replacement, can mutate files before the first journal save.
        // A decision-only refresh with no such work still needs no journal write.
        if apply
            && (standalone.is_some()
                || command_update.is_some()
                || !publication_scratch.is_empty()
                || image_addition.is_some()
                || !aliases.is_empty()
                || plans.iter().any(|(observed, before, after)| {
                    let saved = m.entries.iter().find(|e| e.path == observed.path).unwrap();
                    before != after
                        || saved.upgrade.is_some()
                        || observed.image_base != saved.image_base
                }))
        {
            stage = "upgrade-journal-preflight";
            ensure_journal_unleased(paths)?;
        }
        if let Some((official, accepted)) = standalone {
            report.summary.push(STANDALONE_LAUNCHER.into());
            if apply {
                // The launcher is unchanged; the journal now names the command
                // it runs and its observed bytes, so later upgrades regenerate
                // the same standalone shape instead of the npm shim.
                let launcher = m.npm.join("codex-qb.cmd");
                #[cfg(test)]
                BEFORE_STANDALONE_RECORD.with(|hook| hook.borrow_mut().take().map(|f| f()));
                // Recheck the same owned file and the accepted bytes right
                // before the journal adopts them; any change since the
                // preflight refuses without saving.
                stage = "upgrade-file-preflight";
                let mut held = m
                    .entries
                    .iter()
                    .find(|e| e.path == launcher)
                    .context("Codex 실행기 기록이 없습니다")?
                    .clone();
                held.hash = hash_bytes(&accepted);
                anyhow::ensure!(
                    matches_entry(&held, false)? && fs::read(&launcher)? == accepted,
                    "업그레이드 교체 대상이 변경되었습니다"
                );
                stage = "upgrade-standalone-record";
                m.codex_command = Some(official);
                let e = m
                    .entries
                    .iter_mut()
                    .find(|e| e.path == launcher)
                    .context("Codex 실행기 기록이 없습니다")?;
                e.hash = hash_bytes(&accepted);
                e.payload = Some(protect(&accepted)?);
                validate_manifest(paths, m)?;
                save_manifest(paths, m)?;
            }
        }
        if let Some(command) = command_update {
            report.summary.push(CLAUDE_UPDATED.into());
            if apply {
                // Persist only after every upgrade preflight succeeds, even when
                // all owned launcher/settings bytes are already current.
                m.command = Some(command);
                save_manifest(paths, m)?;
            }
        }
        stage = "upgrade-publication";
        if apply {
            for i in publication_scratch {
                cleanup_publication_scratch(&m.entries[i])?;
            }
        }
        for (observed, before, after) in plans {
            let path = observed.path.clone();
            let i = m.entries.iter().position(|e| e.path == path).unwrap();
            if before != after || m.entries[i].upgrade.is_some() {
                report.changed.push(path.display().to_string());
                report
                    .diff
                    .extend(safe_diff(&path, &before, &after, &secrets));
                if !apply {
                    continue;
                }
                if m.entries[i].upgrade.is_none() {
                    let e = &mut m.entries[i];
                    if !matches_entry(&observed, false)? {
                        bail!("업그레이드 교체 대상이 변경되었습니다");
                    }
                    if let Some(tmp) = &e.pending
                        && exists(tmp)?
                    {
                        bail!("기존 임시 파일을 먼저 확인하세요");
                    }
                    // Bind recovery to the observed input, never to a later rewrite.
                    e.identity = observed.identity;
                    e.image_base = observed.image_base;
                    e.upgrade = Some(Upgrade {
                        old_hash: hash_bytes(&before),
                        old_identity: e
                            .identity
                            .clone()
                            .context("업그레이드 identity가 없습니다")?,
                        hash: hash_bytes(&after),
                        payload: protect(&after)?,
                    });
                    e.pending = None;
                    e.pending_identity = None;
                    save_manifest(paths, m)?;
                }
                resume_upgrade(paths, m, i)?;
            } else if apply && observed.image_base != m.entries[i].image_base {
                // Updating the generated baseline never transfers deletion ownership.
                if !matches_entry(&observed, false)? {
                    bail!("Qi 기준 config 관찰 대상이 변경되었습니다");
                }
                m.entries[i].image_base = observed.image_base;
                save_manifest(paths, m)?;
            }
        }
        if let Some((home, entries)) = image_addition {
            report
                .changed
                .extend(entries.iter().map(|e| e.path.display().to_string()));
            report
                .summary
                .push(format!("이미지 전용 홈: {}", home.display()));
            if apply {
                let start = m.entries.len();
                m.image_home = Some(home);
                m.image_install_pending = true;
                m.install_completed = Some(false);
                m.entries.extend(entries);
                validate_manifest(paths, m)?;
                save_manifest(paths, m)?;
                finish_image_install(paths, m, start)?;
            }
        }
        report
            .changed
            .extend(aliases.iter().map(|p| p.path.display().to_string()));
        if apply && !aliases.is_empty() {
            account_alias::preflight_new(aliases)?;
            m.account_aliases
                .extend(aliases.iter().map(|p| p.record.clone()));
            m.entries.extend(alias_entries);
            m.alias_install_pending = true;
            m.install_completed = Some(false);
            validate_manifest(paths, m)?;
            save_manifest(paths, m)?;
            finish_alias_install(paths, m)?;
        }
        report.warnings.extend(scratch_warnings(m));
        Ok(report)
    })();
    result.context(WireStage(stage))
}

fn cleanup_publication_scratch(e: &Entry) -> Result<()> {
    if !matches_entry(e, false)? || !pending_matches(e, false)? {
        bail!("기존 임시 파일을 먼저 확인하세요");
    }
    // Delete the proven link through its handle, never a swapped path entry.
    let file = OpenOptions::new()
        .read(true)
        .access_mode(0x80000000 | 0x00010000)
        .custom_flags(0x00200000)
        .open(pending_path(e))?;
    let mut info = FileInfo::default();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let held = Identity {
        volume: info.volume,
        index: (u64::from(info.index_high) << 32) | u64::from(info.index_low),
    };
    if e.pending_identity.as_ref() != Some(&held)
        || info.attributes & 0x410 != 0
        || !pending_matches(e, false)?
    {
        bail!("기존 임시 파일을 먼저 확인하세요");
    }
    discard_owned_scratch(&file)?;
    Ok(())
}

fn validate_upgrade_connection(m: &Manifest, e: &Entry, bytes: &[u8]) -> Result<()> {
    let invalid = || anyhow::anyhow!("기존 연결 journal 형식이 올바르지 않습니다");
    let mismatch =
        || anyhow::anyhow!("기존 연결의 포트/키가 현재 설정과 다릅니다. 먼저 unwire를 실행하세요");
    if m.image_home
        .as_ref()
        .is_some_and(|h| e.path == h.join("config.toml"))
    {
        return image_home::validate_config(m, bytes);
    }
    if e.path == m.home.join("config.toml") {
        let saved = unprotect(e.payload.as_deref().ok_or_else(invalid)?)?;
        let parse = |bytes: &[u8]| -> Result<DocumentMut> {
            std::str::from_utf8(strip_utf8_bom(bytes))
                .map_err(|_| invalid())?
                .parse()
                .map_err(|_| invalid())
        };
        let saved = parse(&saved)?;
        let current = parse(bytes)?;
        let expected = saved
            .get("openai_base_url")
            .and_then(toml_edit::Item::as_str);
        if expected.is_none()
            || current
                .get("openai_base_url")
                .and_then(toml_edit::Item::as_str)
                != expected
        {
            return Err(mismatch());
        }
    } else if e
        .path
        .file_name()
        .is_some_and(|name| name == "settings.json")
    {
        let saved = unprotect(e.payload.as_deref().ok_or_else(invalid)?)?;
        let saved: Value = serde_json::from_slice(strip_utf8_bom(&saved)).map_err(|_| invalid())?;
        let current: Value =
            serde_json::from_slice(strip_utf8_bom(bytes)).map_err(|_| invalid())?;
        for key in ["ANTHROPIC_BASE_URL", "ANTHROPIC_AUTH_TOKEN"] {
            let expected = saved
                .get("env")
                .and_then(|env| env.get(key))
                .and_then(Value::as_str);
            let actual = current
                .get("env")
                .and_then(|env| env.get(key))
                .and_then(Value::as_str);
            if expected.is_none() || actual != expected {
                return Err(mismatch());
            }
        }
    }
    Ok(())
}

/// Check the saved plan before any resume write; retained homes build a fresh plan.
fn validate_resume_inputs(paths: &CutoverPaths, options: &WireOptions, m: &Manifest) -> Result<()> {
    let mismatch =
        || anyhow::anyhow!("기존 연결의 포트/키가 현재 설정과 다릅니다. 먼저 unwire를 실행하세요");
    let invalid = || anyhow::anyhow!("기존 연결 journal 형식이 올바르지 않습니다");
    let key = read_key(&paths.client_key)?;
    if m.claude_mode != ClaudeMode::None {
        let home = claude_home(paths)?;
        let claude_payload = if m.claude_mode == ClaudeMode::Dedicated {
            m.entries
                .iter()
                .find(|e| e.path == home.join("settings.json"))
                .and_then(|e| e.payload.as_deref())
                .ok_or_else(invalid)?
        } else {
            &m.claude_payload
        };
        let claude = unprotect(claude_payload).map_err(|_| invalid())?;
        let claude: Value =
            serde_json::from_slice(strip_utf8_bom(&claude)).map_err(|_| invalid())?;
        let env = claude.get("env").ok_or_else(invalid)?;
        if env.get("ANTHROPIC_AUTH_TOKEN").and_then(Value::as_str) != Some(key.as_str())
            || env.get("ANTHROPIC_BASE_URL").and_then(Value::as_str)
                != Some(claude_base_url(options.data_port).as_str())
        {
            return Err(mismatch());
        }
    }
    if m.mode != CodexMode::None {
        let payload = |name: &str| -> Result<Vec<u8>> {
            let e = m
                .entries
                .iter()
                .find(|e| {
                    e.path
                        == if m.mode == CodexMode::Dedicated {
                            m.home.join(name)
                        } else if name == "auth.json" {
                            paths.codex_auth.clone()
                        } else {
                            paths.codex_config.clone()
                        }
                })
                .ok_or_else(invalid)?;
            unprotect(e.payload.as_deref().ok_or_else(invalid)?).map_err(|_| invalid())
        };
        let auth = payload("auth.json")?;
        let auth: Value = serde_json::from_slice(strip_utf8_bom(&auth)).map_err(|_| invalid())?;
        let config = payload("config.toml")?;
        let config = std::str::from_utf8(strip_utf8_bom(&config))
            .map_err(|_| invalid())?
            .parse::<DocumentMut>()
            .map_err(|_| invalid())?;
        if auth.get("auth_mode").and_then(Value::as_str) != Some("apikey")
            || auth.get("OPENAI_API_KEY").and_then(Value::as_str) != Some(key.as_str())
            || config
                .get("openai_base_url")
                .and_then(toml_edit::Item::as_str)
                != Some(codex_base_url(options.data_port).as_str())
        {
            return Err(mismatch());
        }
    }
    // Validate every protected file payload even if no file needs rewriting.
    // Keep semantic key/port diagnostics above, without exposing payload text.
    for e in m.entries.iter().filter(|e| e.kind == Kind::File) {
        let bytes = unprotect(e.payload.as_deref().ok_or_else(invalid)?).map_err(|_| invalid())?;
        if hash_bytes(&bytes) != e.hash {
            return Err(invalid());
        }
        if m.image_home
            .as_ref()
            .is_some_and(|h| e.path == h.join("config.toml"))
        {
            if let Some(base) = &e.image_base {
                image_home::validate_config(m, &unprotect(base)?)?;
            }
            image_home::validate_config(m, &bytes)?;
        }
    }
    if m.claude_mode == ClaudeMode::Default
        && hash_bytes(&unprotect(&m.claude_payload).map_err(|_| invalid())?) != m.claude_after
    {
        return Err(invalid());
    }
    Ok(())
}

/// R5: an explicit `--claude-main-cache-ttl` on an existing dedicated journal
/// changes only the saved decision. It is saved first, in one atomic side-file
/// write, so a later refused file refresh leaves the new decision in place.
/// Refresh and `--force` without the option never change it.
pub(super) fn wire(
    paths: &CutoverPaths,
    apply: bool,
    options: WireOptions,
    mode: CodexMode,
    claude_mode: ClaudeMode,
    task_query: &dyn Fn(&str) -> Option<bool>,
) -> Result<Report> {
    let mut lines = if claude_mode == ClaudeMode::Dedicated {
        decision_lines(paths, apply, options.claude_main_cache_ttl)?
    } else {
        Vec::new()
    };
    let result = wire_files(paths, apply, options, mode, claude_mode, task_query);
    // After writing, judge the journal as the launcher will read it.
    if apply
        && claude_mode == ClaudeMode::Dedicated
        && let Some(line) = current_folder_line(paths, None)
    {
        lines.push(line);
    }
    match result {
        Ok(mut report) => {
            report.summary.splice(0..0, lines);
            Ok(report)
        }
        Err(error) => {
            // The decision does not depend on the files; report both outcomes.
            for line in lines {
                eprintln!("{line}");
            }
            Err(error)
        }
    }
}

/// Do not enter the wire/upgrade planner when an existing user wants only
/// the Claude cache preference. In particular, leave Codex files untouched.
pub(crate) fn cache_only(
    paths: &CutoverPaths,
    apply: bool,
    wanted: MainCacheTtl,
) -> Result<Vec<String>> {
    let old = load_manifest(paths)?;
    if old.retained || old.claude_mode != ClaudeMode::Dedicated {
        bail!(CACHE_TTL_DEDICATED_ONLY);
    }
    validate_manifest(paths, &old)?;
    let mut lines = decision_lines(paths, apply, Some(wanted))?;
    if apply && let Some(line) = current_folder_line(paths, None) {
        lines.push(line);
    }
    Ok(lines)
}

/// R5 decision lines of `wire`: the saved decision (saved here when it changes
/// and `apply`), and in a preview the current-folder judgment.
fn decision_lines(
    paths: &CutoverPaths,
    apply: bool,
    wanted: Option<MainCacheTtl>,
) -> Result<Vec<String>> {
    let mut lines = Vec::new();
    let after = if paths.journal().exists() {
        match load_manifest(paths) {
            Ok(old) if !old.retained && old.claude_mode == ClaudeMode::Dedicated => {
                let before = saved_decision(&paths.journal(), &old);
                let before_label = before.map_or_else(|why| why, decision_label);
                match wanted {
                    Some(wanted) if before != Ok(Some(wanted)) => {
                        validate_manifest(paths, &old)?;
                        if apply {
                            // Keep the journal intact even when readers hold it open.
                            #[cfg(test)]
                            interrupt(&paths.journal(), "decision-before-save")?;
                            save_decision(&paths.journal(), wanted)?;
                            #[cfg(test)]
                            interrupt(&paths.journal(), "decision-after-save")?;
                        }
                        lines.push(format!(
                            "주 대화 캐시 수명 결정: {} → {}{}",
                            before_label,
                            decision_label(Some(wanted)),
                            if apply { " (저장함)" } else { "" }
                        ));
                        Some(Some(wanted))
                    }
                    _ => {
                        lines.push(format!("주 대화 캐시 수명 결정: {before_label} (그대로)"));
                        before.ok()
                    }
                }
            }
            // A retained home gets a fresh plan, which records the option or 1h.
            Ok(old) if old.retained && old.claude_mode == ClaudeMode::Dedicated => {
                let decision = wanted.unwrap_or(MainCacheTtl::OneHour);
                lines.push(format!(
                    "주 대화 캐시 수명 결정: 새 설치 → {}",
                    decision_label(Some(decision))
                ));
                Some(Some(decision))
            }
            Ok(_) => {
                lines.push("주 대화 캐시 수명 결정: 기존 연결이 Claude 별도 설정이 아님".into());
                None
            }
            Err(_) if wanted.is_some() => {
                bail!("연결 기록을 읽지 못해 주 대화 캐시 수명 결정을 바꾸지 않았습니다")
            }
            Err(_) => {
                lines.push("주 대화 캐시 수명 결정: 연결 기록을 읽지 못함".into());
                None
            }
        }
    } else {
        let decision = wanted.unwrap_or(MainCacheTtl::OneHour);
        lines.push(format!(
            "주 대화 캐시 수명 결정: 새 설치 → {}",
            decision_label(Some(decision))
        ));
        Some(Some(decision))
    };
    // The preview judges a launch now, through the launcher's own install-state
    // gates, with the decision this command would save.
    if !apply && let Some(line) = current_folder_line(paths, after) {
        lines.push(line);
    }
    Ok(lines)
}

/// The current-folder line of `wire`. `decision` replaces the saved decision
/// in a preview; the install-state gates are always the launcher's.
fn current_folder_line(
    paths: &CutoverPaths,
    decision: Option<Option<MainCacheTtl>>,
) -> Option<String> {
    let home = claude_home(paths).ok()?;
    let user = home.parent()?;
    let wiring = match (journal_wiring(&paths.journal()), decision) {
        (Wiring::Decided(_), Some(decision)) => Wiring::Decided(decision),
        (wiring, _) => wiring,
    };
    Some(format!(
        "현재 폴더에서 claude-qb를 실행하면: {}",
        current_folder(wiring, user).text()
    ))
}

/// Install-state gates of the saved decision, shared by the launcher, the
/// `wire` preview and `doctor`. Read the cache preference only after validating the install state.
fn journal_wiring(journal: &Path) -> Wiring {
    journal_manifest(journal).map_or_else(Wiring::Unavailable, |m| {
        saved_decision(journal, &m).map_or_else(Wiring::Unavailable, Wiring::Decided)
    })
}

/// R5 decision file next to the wiring journal. `wire --claude-main-cache-ttl`
/// on an existing install writes only this file, even under a journal lease.
const DECISION_FILE: &str = "claude-main-cache-ttl.json";
const DECISION_UNREADABLE: &str = "주 대화 캐시 수명 결정 기록을 읽지 못함";

#[derive(Serialize, Deserialize)]
struct DecisionFile {
    schema: u8,
    claude_main_cache_ttl: MainCacheTtl,
}

fn decision_path(journal: &Path) -> PathBuf {
    journal.with_file_name(DECISION_FILE)
}

/// The saved decision: the side file when present, else the journal field
/// (installs and journals from before the side file).
fn saved_decision(
    journal: &Path,
    m: &Manifest,
) -> std::result::Result<Option<MainCacheTtl>, &'static str> {
    match fs::read(decision_path(journal)) {
        Ok(bytes) => serde_json::from_slice::<DecisionFile>(&bytes)
            .ok()
            .filter(|d| d.schema == 1)
            .map(|d| Some(d.claude_main_cache_ttl))
            .ok_or(DECISION_UNREADABLE),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(m.claude_main_cache_ttl),
        Err(_) => Err(DECISION_UNREADABLE),
    }
}

fn save_decision(journal: &Path, decision: MainCacheTtl) -> Result<()> {
    atomic_json(
        &decision_path(journal),
        &DecisionFile {
            schema: 1,
            claude_main_cache_ttl: decision,
        },
    )
}

fn remove_decision(journal: &Path) -> Result<()> {
    let path = decision_path(journal);
    ancestors_safe(&path)?;
    match fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

fn journal_manifest(journal: &Path) -> std::result::Result<Manifest, &'static str> {
    match journal.try_exists() {
        Ok(true) => {}
        Ok(false) => return Err("Claude 별도 설정 배선이 없음"),
        Err(_) => return Err("배선 기록을 읽지 못함"),
    }
    let Ok(m) = load_manifest_at(journal) else {
        return Err("배선 기록을 읽지 못함");
    };
    if m.claude_mode != ClaudeMode::Dedicated {
        return Err("Claude 별도 설정 배선이 아님");
    }
    if m.retained {
        return Err("보존 상태의 설치");
    }
    if !completed_install(&m).unwrap_or(false) {
        return Err("설치가 완료되지 않음");
    }
    Ok(m)
}

/// The dedicated `settings.json` recorded at install (design 4.2).
fn recorded_dedicated_settings(m: &Manifest) -> Option<&Path> {
    m.entries.iter().map(|e| e.path.as_path()).find(|path| {
        path.file_name() == Some(std::ffi::OsStr::new("settings.json"))
            && path.parent().and_then(Path::file_name) == Some(std::ffi::OsStr::new(".claude-qb"))
    })
}

/// Windows path spelling for comparison only: no `\\?\` prefix, one separator
/// kind, no repeated or trailing separators, case folded.
fn comparable_path(path: &Path) -> String {
    let text = path.to_string_lossy().replace('/', "\\");
    let (unc, rest) = if let Some(rest) = text.strip_prefix("\\\\?\\UNC\\") {
        (true, rest)
    } else if let Some(rest) = text.strip_prefix("\\\\?\\") {
        (false, rest)
    } else if let Some(rest) = text.strip_prefix("\\\\") {
        (true, rest)
    } else {
        (false, text.as_str())
    };
    let parts: Vec<&str> = rest.split('\\').filter(|part| !part.is_empty()).collect();
    let joined = parts.join("\\").to_lowercase();
    if unc { format!("\\\\{joined}") } else { joined }
}

/// R5 launch-time view of the saved decision. The launcher's `--settings` must
/// be the dedicated settings path recorded at install.
pub(crate) fn launch_cache_ttl(qb_home: &Path, settings: Option<&Path>) -> Wiring {
    let m = match journal_manifest(&qb_home.join("journal").join("wiring.json")) {
        Ok(m) => m,
        Err(why) => return Wiring::Unavailable(why),
    };
    let Some(recorded) = recorded_dedicated_settings(&m) else {
        return Wiring::Unavailable("배선 기록을 읽지 못함");
    };
    let recorded = comparable_path(recorded);
    if settings.is_none_or(|path| comparable_path(path) != recorded) {
        return Wiring::Unavailable("--settings 경로가 기록과 다름");
    }
    let journal = qb_home.join("journal").join("wiring.json");
    saved_decision(&journal, &m).map_or_else(Wiring::Unavailable, Wiring::Decided)
}

fn wire_files(
    paths: &CutoverPaths,
    apply: bool,
    options: WireOptions,
    mode: CodexMode,
    claude_mode: ClaudeMode,
    task_query: &dyn Fn(&str) -> Option<bool>,
) -> Result<Report> {
    let desired_aliases = account_alias::desired(paths, mode)?;
    let count = active_linked_count(&paths.qb_home)?;
    check_cpa_dependency(count, &options)?;
    let mut retained_home = false;
    let mut retained_entries = Vec::new();
    if paths.journal().exists() {
        let mut old: Manifest =
            serde_json::from_slice(&fs::read(paths.journal())?).map_err(|_| {
                anyhow::anyhow!("이미 연결 journal이 있습니다. 먼저 unwire를 실행하세요")
            })?;
        validate_manifest(paths, &old)?;
        if old.mode != mode {
            bail!("journal의 Codex 모드가 다릅니다. 먼저 unwire를 실행하세요");
        }
        if old.claude_mode != claude_mode {
            bail!("journal의 Claude 모드가 다릅니다. 먼저 unwire를 실행하세요");
        }
        if claude_mode == ClaudeMode::Dedicated
            && paths.claude_command.as_ref() != old.command.as_ref().map(|c| &c.path)
        {
            bail!("Claude 실행 파일이 변경되었습니다. 먼저 unwire를 실행하세요");
        }
        let command_update = old
            .command
            .as_ref()
            .map(refreshed_command)
            .transpose()?
            .flatten();
        let command_updated = command_update.is_some();
        if !old.retained {
            let aliases = account_alias::additions(&desired_aliases, &old.account_aliases)?;
            account_alias::preflight_new(&aliases)?;
            account_alias::preflight_saved(&old, false)?;
            // Recover the saved transaction first; additions publish only after
            // it and any Qi extension finish. All alias conflicts preflight above.
            if old
                .entries
                .iter()
                .any(|e| e.removed || e.original.as_ref().is_some_and(|o| o.restoring))
                || old.optional_restored
            {
                bail!("부분 해제 journal입니다. unwire를 먼저 완료하세요");
            }
            if old.alias_install_pending {
                if apply {
                    validate_resume_inputs(paths, &options, &old)?;
                    finish_alias_install(paths, &mut old)?;
                    return upgrade_completed(
                        paths,
                        &mut old,
                        true,
                        options.force,
                        command_update,
                        &aliases,
                    );
                }
                return Ok(Report {
                    summary: vec!["요약: journal에서 계정 별칭 연결을 재개합니다".into()],
                    changed: old
                        .entries
                        .iter()
                        .filter(|e| {
                            account_alias::allowed(&old.npm, &old.account_aliases, &e.path)
                                && !e.done
                        })
                        .map(|e| e.path.display().to_string())
                        .collect(),
                    warnings: scratch_warnings(&old),
                    ..Report::default()
                });
            }
            if old.image_install_pending {
                if apply {
                    validate_resume_inputs(paths, &options, &old)?;
                    finish_image_install(paths, &mut old, 0)?;
                    return upgrade_completed(
                        paths,
                        &mut old,
                        true,
                        options.force,
                        command_update,
                        &aliases,
                    );
                }
                return Ok(Report {
                    summary: vec!["요약: journal에서 Qi 확장을 재개합니다".into()],
                    changed: old
                        .entries
                        .iter()
                        .filter(|e| image_home::allowed(&old, &e.path) && !e.done)
                        .map(|e| e.path.display().to_string())
                        .collect(),
                    warnings: scratch_warnings(&old),
                    ..Report::default()
                });
            }
            if completed_install(&old)? {
                if apply {
                    validate_resume_inputs(paths, &options, &old)?;
                }
                return upgrade_completed(
                    paths,
                    &mut old,
                    apply,
                    options.force,
                    command_update,
                    &aliases,
                );
            }
            let mut report = Report {
                summary: vec!["요약: 기존 journal에서 연결을 재개합니다".into()],
                ..Report::default()
            };
            if command_updated {
                report.summary.push(CLAUDE_UPDATED.into());
            }
            if apply {
                validate_resume_inputs(paths, &options, &old)?;
                ensure_journal_unleased(paths)?;
                // An explicit opt-out also applies to optional actions saved
                // before an interrupted install. Keep all other recovery state.
                if !options.autostart
                    && old.install_completed != Some(true)
                    && old.autostart.take().is_some()
                {
                    save_manifest(paths, &old)?;
                }
                // Keep the old observation through all existing install checks
                // and recovery writes. Failed/interrupted resumes must still
                // detect the update and show its notice on the next retry.
                install(paths, &mut old)?;
                if let Some(command) = command_update {
                    old.command = Some(command);
                    save_manifest(paths, &old)?;
                }
                if !aliases.is_empty()
                    || (old.mode == CodexMode::Dedicated && old.image_home.is_none())
                {
                    let migration =
                        upgrade_completed(paths, &mut old, true, options.force, None, &aliases)?;
                    report.summary.extend(migration.summary);
                    report.changed.extend(migration.changed);
                    report.diff.extend(migration.diff);
                    report.warnings.extend(migration.warnings);
                }
            }
            report.warnings.extend(scratch_warnings(&old));
            return Ok(report);
        }
        retained_home = true;
        for e in old.entries.iter().filter(|e| !e.removed) {
            if e.kind != Kind::Directory || !matches_entry(e, false)? {
                bail!("보존된 홈의 identity가 다릅니다");
            }
        }
        retained_entries.extend(old.entries.into_iter().filter(|e| !e.removed));
    }
    account_alias::preflight_new(&desired_aliases)?;
    let key = if apply {
        read_key(&paths.client_key)?
    } else {
        "<client key>".into()
    };
    let claude_before = if claude_mode == ClaudeMode::Default {
        fs::read(&paths.claude_settings).context("Claude 설정을 읽지 못했습니다")?
    } else {
        Vec::new()
    };
    let json: Value = if claude_mode == ClaudeMode::Default {
        serde_json::from_slice(strip_utf8_bom(&claude_before))
            .map_err(|_| anyhow::anyhow!("Claude 설정 형식이 올바르지 않습니다"))?
    } else {
        Value::Null
    };
    let claude_after = if claude_mode == ClaudeMode::Default {
        preserved_bytes_from_original(
            &claude_before,
            &claude_bytes(
                &paths.claude_settings,
                &claude_base_url(options.data_port),
                &key,
            )?,
        )
    } else {
        Vec::new()
    };
    let mut secrets = Vec::new();
    if apply {
        string_patterns(&key, &mut secrets);
    }
    json_strings(&json, &mut secrets);
    let mut entries = retained_entries;
    let mode_label = match mode {
        CodexMode::Default => "기본 홈",
        CodexMode::Dedicated => "별도 홈",
        CodexMode::None => "연결 안 함",
    };
    let mut report = Report {
        summary: vec![format!(
            "요약: Codex {mode_label}, Claude {}",
            match claude_mode {
                ClaudeMode::Default => "연결 계획",
                ClaudeMode::Dedicated => "별도 설정 연결 계획",
                ClaudeMode::None => "연결 안 함",
            }
        )],
        ..Report::default()
    };
    if claude_mode == ClaudeMode::Default {
        report.diff.extend(safe_diff(
            &paths.claude_settings,
            &claude_before,
            &claude_after,
            &secrets,
        ));
    }
    let command = if claude_mode == ClaudeMode::Dedicated {
        if !paths.npm_dir.is_dir() {
            bail!("npm 디렉터리가 없습니다. Claude 설치를 확인하세요");
        }
        let command = paths.claude_command.as_ref().context(
            "PATH에서 안전한 Claude 실행 파일을 찾지 못했습니다. Claude 설치를 확인하세요",
        )?;
        let record = command_record(command)?;
        let home = claude_home(paths)?;
        if exists(&home)?
            && !(retained_home
                && entries.iter().any(|e| {
                    e.path == home
                        && e.kind == Kind::Directory
                        && matches_entry(e, false).unwrap_or(false)
                }))
        {
            bail!("전용 Claude 홈이 이미 존재합니다. 덮어쓰지 않습니다");
        }
        let settings = dedicated_claude_title_bytes(&serde_json::to_vec(
            &serde_json::json!({"env": {
                "ANTHROPIC_BASE_URL": claude_base_url(options.data_port), "ANTHROPIC_AUTH_TOKEN": key
            }}),
        )?)?;
        add_dirs(&mut entries, &home, apply)?;
        entries.push(new_entry(
            home.join("settings.json"),
            Kind::File,
            None,
            Some(&settings),
            apply,
        )?);
        entries.push(new_entry(
            paths.npm_dir.join("claude-qb.cmd"),
            Kind::File,
            None,
            Some(&claude_launcher(command)?),
            apply,
        )?);
        report.summary.push(format!(
            "Claude 별도 설정: {}",
            home.join("settings.json").display()
        ));
        report.summary.push(format!(
            "실행 파일: {}",
            paths.npm_dir.join("claude-qb.cmd").display()
        ));
        report.diff.extend(safe_diff(
            &home.join("settings.json"),
            &[],
            &settings,
            &secrets,
        ));
        report.diff.extend(safe_diff(
            &paths.npm_dir.join("claude-qb.cmd"),
            &[],
            &claude_launcher(command)?,
            &secrets,
        ));
        report.warnings.push("claude-qb로 시작한 세션만 quota-baton을 거칩니다. 기본 Claude 설정은 그대로이며 기록과 이어 열기는 양방향으로 공유합니다.".into());
        Some(record)
    } else {
        None
    };
    if mode == CodexMode::Dedicated {
        if !paths.npm_dir.is_dir() || !paths.npm_dir.join("codex.cmd").is_file() {
            bail!("npm 디렉터리 또는 codex.cmd가 없습니다. Codex 설치를 확인하세요");
        }
        if exists(&paths.codex_qb_home)? && !retained_home {
            bail!("전용 Codex 홈이 이미 존재합니다. 덮어쓰지 않습니다");
        }
        let config = config_bytes(paths, options.data_port)?;
        let doc = parse_config(paths)?;
        toml_strings(doc.as_item(), &mut secrets);
        let mut config_diff = safe_diff(
            &paths.codex_qb_home.join("config.toml"),
            &fs::read(&paths.codex_config)?,
            &config,
            &secrets,
        );
        config_diff[0] = format!("--- {} (원본, 바뀌지 않음)", paths.codex_config.display());
        config_diff[1] = format!(
            "+++ {} (새로 만듦)",
            paths.codex_qb_home.join("config.toml").display()
        );
        report.diff.extend(config_diff);
        report.diff.extend([
            "auth.json: {\"auth_mode\":\"apikey\",\"OPENAI_API_KEY\":\"<client key>\"}".into(),
        ]);
        report
            .summary
            .push(format!("전용 홈: {}", paths.codex_qb_home.display()));
        report.summary.push(format!(
            "실행 파일: {}",
            paths.npm_dir.join("codex-qb.cmd").display()
        ));
        report.warnings.extend([USAGE.into(), HERDR.into()]);
        add_dirs(&mut entries, &paths.codex_qb_home, apply)?;
        add_dirs(&mut entries, &paths.codex_qb_home.join("log"), apply)?;
        entries.push(new_entry(
            paths.codex_qb_home.join("config.toml"),
            Kind::File,
            None,
            Some(&config),
            apply,
        )?);
        let auth = serde_json::to_vec_pretty(
            &serde_json::json!({"auth_mode":"apikey", "OPENAI_API_KEY":key}),
        )?;
        entries.push(new_entry(
            paths.codex_qb_home.join("auth.json"),
            Kind::File,
            None,
            Some(&auth),
            apply,
        )?);
        let source = paths
            .codex_config
            .parent()
            .context("Codex 원본 홈이 없습니다")?;
        for name in SHARED {
            let target = source.join(name);
            if exists(&target)? {
                if !target.is_dir() {
                    bail!("공유 디렉터리 원본이 아닙니다");
                }
                entries.push(new_entry(
                    paths.codex_qb_home.join(name),
                    Kind::Junction,
                    Some(target),
                    None,
                    apply,
                )?);
            }
        }
        for name in ["AGENTS.md", "hooks.json"] {
            let target = source.join(name);
            if exists(&target)? {
                if reparse(&target)? || !target.is_file() {
                    bail!("공유 원본이 일반 파일이 아닙니다");
                }
                let mut e = new_entry(
                    paths.codex_qb_home.join(name),
                    Kind::Hardlink,
                    Some(target.clone()),
                    None,
                    apply,
                )?;
                e.hash = hash_file(&target)?;
                e.identity = Some(identity(&target)?);
                entries.push(e);
            }
        }
        entries.push(new_entry(
            paths.npm_dir.join("codex-qb.cmd"),
            Kind::File,
            None,
            Some(&launcher()?),
            apply,
        )?);
        entries.extend(account_alias::entries_for_new(&desired_aliases, apply)?);
        let (_, image_entries) = image_home::plan(paths, &entries, &config, apply)?;
        entries.extend(image_entries);
        for e in &entries {
            if e.original.is_none()
                && exists(&e.path)?
                && !(e.done && e.kind == Kind::Directory && matches_entry(e, false)?)
            {
                bail!("생성 경로가 이미 존재합니다: {}", e.path.display());
            }
            if e.kind == Kind::File && exists(&e.path.with_extension("qb-pending"))? {
                bail!("임시 경로가 이미 존재합니다");
            }
        }
    }
    for e in &entries {
        if e.original.is_none()
            && exists(&e.path)?
            && !(e.done && e.kind == Kind::Directory && matches_entry(e, false)?)
        {
            bail!("생성 경로가 이미 존재합니다: {}", e.path.display());
        }
    }
    if mode == CodexMode::Default {
        let auth: Value = serde_json::from_str(&read_text(&paths.codex_auth)?)
            .map_err(|_| anyhow::anyhow!("Codex auth.json 형식이 올바르지 않습니다"))?;
        if apply && auth.get("auth_mode").and_then(Value::as_str) != Some("apikey") {
            bail!("기본 Codex auth.json이 apikey 인증이 아니어서 연결을 중단했습니다.");
        }
        json_strings(&auth, &mut secrets);
        let config = preserved_bytes(
            &paths.codex_config,
            &codex_config_bytes(
                &paths.codex_config,
                &codex_base_url(options.data_port),
                &key,
            )?,
        )?;
        let auth = preserved_bytes(
            &paths.codex_auth,
            &codex_auth_bytes(&paths.codex_auth, &key)?,
        )?;
        for (path, bytes) in [(&paths.codex_config, config), (&paths.codex_auth, auth)] {
            let before = fs::read(path)?;
            if path == &paths.codex_config {
                toml_strings(
                    read_text(path)?
                        .parse::<DocumentMut>()
                        .map_err(|_| anyhow::anyhow!("Codex config 형식이 올바르지 않습니다"))?
                        .as_item(),
                    &mut secrets,
                );
            } else {
                json_strings(
                    &serde_json::from_slice::<Value>(strip_utf8_bom(&before))?,
                    &mut secrets,
                );
            }
            report
                .diff
                .extend(safe_diff(path, &before, &bytes, &secrets));
            entries.push(existing_entry(path.clone(), &bytes, apply)?);
        }
        for path in &paths.codex_session_auth {
            if normal_path(path).contains("\\.codex-acct\\") || !path.exists() {
                continue;
            }
            if session_journal(path, &key)?.is_some() {
                let bytes = preserved_bytes(path, &codex_auth_bytes(path, &key)?)?;
                entries.push(existing_entry(path.clone(), &bytes, apply)?);
            }
        }
        if options.detach_chatgpt_session_homes
            && let Some(path) = paths.session_homes_file.as_ref().filter(|p| p.exists())
        {
            let homes = paths
                .codex_session_homes
                .iter()
                .filter(|h| session_home_is_detachable(h))
                .cloned()
                .collect::<Vec<_>>();
            let bytes = detach_chatgpt_session_homes(path, &homes)?;
            entries.push(existing_entry(path.clone(), &bytes, apply)?);
        }
    }
    report
        .changed
        .extend(entries.iter().map(|e| e.path.display().to_string()));
    if claude_mode == ClaudeMode::Default {
        report
            .changed
            .push("claude.env.ANTHROPIC_BASE_URL / ANTHROPIC_AUTH_TOKEN".into());
    }
    let mut manifest = Manifest {
        schema: 3,
        codex_command: None,
        mode,
        claude_mode,
        command,
        home: paths.codex_qb_home.clone(),
        image_home: if mode == CodexMode::Dedicated {
            Some(image_home::path(&paths.codex_qb_home)?)
        } else {
            None
        },
        image_install_pending: false,
        alias_install_pending: false,
        account_aliases: desired_aliases.iter().map(|p| p.record.clone()).collect(),
        npm: paths.npm_dir.clone(),
        claude: paths.claude_settings.clone(),
        claude_before: hash_bytes(&claude_before),
        claude_after: hash_bytes(&claude_after),
        claude_original: if apply {
            protect(&claude_before)?
        } else {
            String::new()
        },
        claude_payload: if apply {
            protect(&claude_after)?
        } else {
            String::new()
        },
        claude_identity: if claude_mode == ClaudeMode::Default {
            Some(identity(&paths.claude_settings)?)
        } else {
            None
        },
        claude_restored: claude_mode != ClaudeMode::Default,
        autostart: if options.autostart {
            let (before, before_type) = read_autostart()?;
            Some(OptionalActionJournal {
                before,
                before_type,
                after: tray_autostart_command()?,
                after_type: REG_SZ.0,
            })
        } else {
            None
        },
        tasks: if options.disable_cpa_tasks {
            cpa_task_journal(task_query)?
        } else {
            Vec::new()
        },
        optional_restored: false,
        retained: false,
        install_completed: Some(false),
        entries,
        // A fresh dedicated Claude install starts at the D40 default unless the
        // user chose explicitly; it is saved with the first journal write.
        claude_main_cache_ttl: (claude_mode == ClaudeMode::Dedicated).then(|| {
            options
                .claude_main_cache_ttl
                .unwrap_or(MainCacheTtl::OneHour)
        }),
    };
    validate_manifest(paths, &manifest)?;
    if !apply {
        return Ok(report);
    }
    ensure_journal_unleased(paths)?;
    // A side file left by an interrupted unwire must not override the fresh
    // decision. Only clear it after validating the whole installation plan.
    remove_decision(&paths.journal())?;
    save_manifest(paths, &manifest)?;
    install(paths, &mut manifest)?;
    report.warnings.extend(scratch_warnings(&manifest));
    Ok(report)
}

/// Patch only the two owned env members; keep all other text and ordering.
fn restore_claude_env_text(original: &[u8], current: &str) -> Result<String> {
    let invalid = || anyhow::anyhow!("Claude 설정 복구 형식이 올바르지 않습니다");
    let original = std::str::from_utf8(original)
        .map_err(|_| invalid())?
        .trim_start_matches('\u{feff}');
    let before: Value = serde_json::from_str(original).map_err(|_| invalid())?;
    let mut expected: Value = serde_json::from_str(current).map_err(|_| invalid())?;
    let env = expected
        .get_mut("env")
        .and_then(Value::as_object_mut)
        .context("Claude env가 없습니다")?;
    let mut text = current.to_owned();
    for key in ["ANTHROPIC_BASE_URL", "ANTHROPIC_AUTH_TOKEN"] {
        let value = before.get("env").and_then(|env| env.get(key));
        if let Some(v) = value {
            env.insert(key.into(), v.clone());
        } else {
            env.remove(key);
        }
        // Use the established string/span helper whenever the key is present.
        if let Some(updated) = value
            .and_then(Value::as_str)
            .and_then(|v| replace_json_string_in_env(&text, key, v))
        {
            text = updated;
            continue;
        }
        let (start, end) =
            json_object_span(&text, "env").context("Claude env 위치를 찾지 못했습니다")?;
        let mut object = text[start..end].to_owned();
        let members = json_member_spans(&object).ok_or_else(invalid)?;
        if let Some((index, member)) = members
            .iter()
            .enumerate()
            .find(|(_, member)| member.0 == key)
        {
            if let Some(value) = value {
                object.replace_range(member.2..member.3, &serde_json::to_string(value)?);
            } else {
                // Drop only the member and one separator, preserving surrounding whitespace.
                let range = if index + 1 < members.len() {
                    let comma = object[member.3..members[index + 1].1]
                        .find(',')
                        .ok_or_else(invalid)?
                        + member.3;
                    member.1..comma + 1
                } else if index > 0 {
                    let previous = &members[index - 1];
                    let comma =
                        object[previous.3..member.1].find(',').ok_or_else(invalid)? + previous.3;
                    comma..member.3
                } else {
                    member.1..member.3
                };
                object.replace_range(range, "");
            }
        } else if let Some(value) = value {
            let insertion = format!(
                "{}{}:{}",
                if members.is_empty() { "" } else { "," },
                serde_json::to_string(key)?,
                serde_json::to_string(value)?
            );
            let position = members.last().map_or(1, |member| member.3);
            object.insert_str(position, &insertion);
        }
        text.replace_range(start..end, &object);
    }
    // The old span helper can encounter a similarly named nested object first.
    // A semantic equality check prevents writing anything outside root.env.
    let actual: Value = serde_json::from_str(&text).map_err(|_| invalid())?;
    if actual != expected {
        return Err(invalid());
    }
    Ok(text)
}

/// Direct object members as (decoded key, key start, value start, value end).
fn json_member_spans(text: &str) -> Option<Vec<(String, usize, usize, usize)>> {
    let mut members = Vec::new();
    let bytes = text.as_bytes();
    let mut position = 1;
    loop {
        while bytes.get(position).is_some_and(u8::is_ascii_whitespace) {
            position += 1;
        }
        if bytes.get(position) == Some(&b'}') {
            return Some(members);
        }
        let key_start = position;
        let mut key = serde_json::Deserializer::from_str(&text[position..]).into_iter::<String>();
        let name = key.next()?.ok()?;
        position += key.byte_offset();
        while bytes.get(position).is_some_and(u8::is_ascii_whitespace) {
            position += 1;
        }
        if bytes.get(position) != Some(&b':') {
            return None;
        }
        position += 1;
        while bytes.get(position).is_some_and(u8::is_ascii_whitespace) {
            position += 1;
        }
        let value_start = position;
        let mut value = serde_json::Deserializer::from_str(&text[position..]).into_iter::<Value>();
        value.next()?.ok()?;
        position += value.byte_offset();
        members.push((name, key_start, value_start, position));
        while bytes.get(position).is_some_and(u8::is_ascii_whitespace) {
            position += 1;
        }
        match bytes.get(position) {
            Some(b',') => position += 1,
            Some(b'}') => return Some(members),
            _ => return None,
        }
    }
}

pub(super) fn unwire(paths: &CutoverPaths, apply: bool, force: bool) -> Result<Report> {
    if apply {
        ensure_journal_unleased(paths)?;
    }
    let mut m: Manifest = serde_json::from_slice(&fs::read(paths.journal())?)
        .map_err(|_| anyhow::anyhow!("dedicated journal 형식이 올바르지 않습니다"))?;
    validate_manifest(paths, &m)?;
    account_alias::preflight_saved(&m, force)?;
    let mut report = Report {
        summary: vec!["요약: journal에 기록된 연결만 되돌립니다".into()],
        ..Report::default()
    };
    report.warnings.extend(scratch_warnings(&m));
    report.changed.extend(
        m.entries
            .iter()
            .filter(|e| !e.removed)
            .map(|e| e.path.display().to_string()),
    );
    if m.mode == CodexMode::Dedicated && exists(&m.home.join("sessions"))? {
        report.warnings.push(format!(
            "세션 기록을 보존합니다: {}",
            m.home.join("sessions").display()
        ));
    }
    if !apply {
        return Ok(report);
    }
    // Resolve only durable upgrade intents before deleting anything.
    // Force cannot bless substituted or edited in-flight old/new objects.
    for e in m.entries.iter().filter(|e| e.upgrade.is_some()) {
        upgrade_state(e)?;
    }
    for i in 0..m.entries.len() {
        if m.entries[i].upgrade.is_some() {
            resume_upgrade(paths, &mut m, i)?;
        }
    }
    let mut refused = Vec::new();
    for i in (0..m.entries.len()).rev() {
        let e = &m.entries[i];
        if e.removed {
            continue;
        }
        ancestors_safe(&e.path)?;
        if let Some(original) = e.original.clone() {
            if !original.restoring {
                if identity(&e.path)? == original.identity && hash_file(&e.path)? == original.hash {
                    if let Some(tmp) = &e.pending
                        && exists(tmp)?
                    {
                        if e.pending_identity.is_some() && pending_matches(e, true)? {
                            fs::remove_file(tmp)?;
                        } else if scratch_scoped(e, tmp) {
                            report.warnings.push(format!(
                                "identity가 기록되지 않은 임시 경로를 보존합니다: {}",
                                tmp.display()
                            ));
                        } else {
                            refused.push(tmp.display().to_string());
                            continue;
                        }
                    }
                    m.entries[i].removed = true;
                    save_manifest(paths, &m)?;
                    continue;
                }
                if !matches_entry(e, force)? {
                    refused.push(e.path.display().to_string());
                    continue;
                }
                let bytes = if hash_file(&e.path)? == e.hash {
                    unprotect(&original.payload)?
                } else {
                    restore_existing_text(paths, e)?
                };
                let path = e.path.clone();
                let mut reverse = existing_entry(path, &bytes, true)?;
                reverse.original.as_mut().unwrap().restoring = true;
                // Keep any old unproven scratch visible in the durable record.
                reverse.abandoned.extend(e.abandoned.clone());
                if let Some(tmp) = &e.pending
                    && exists(tmp)?
                {
                    if pending_matches(e, false)? {
                        fs::remove_file(tmp)?;
                    } else {
                        refused.push(tmp.display().to_string());
                        continue;
                    }
                }
                m.entries[i] = reverse;
                save_manifest(paths, &m)?;
            }
            install_existing(paths, &mut m, i)?;
            m.entries[i].identity = Some(identity(&m.entries[i].path)?);
            m.entries[i].removed = true;
            save_manifest(paths, &m)?;
            continue;
        }
        if let Some(tmp) = e.pending.as_ref().filter(|_| !e.removed)
            && exists(tmp)?
        {
            if e.pending_identity.is_none() && scratch_scoped(e, tmp) {
                report.warnings.push(format!(
                    "identity가 기록되지 않은 임시 경로를 보존합니다: {}",
                    tmp.display()
                ));
            } else if e.kind == Kind::File && pending_matches(e, force || !e.done)? {
                fs::remove_file(tmp)?;
            } else if e.kind == Kind::Directory || e.kind == Kind::Junction {
                let mut scratch = e.clone();
                scratch.path = tmp.clone();
                scratch.identity = e.pending_identity.clone();
                let empty_backing = e.kind == Kind::Junction
                    && !reparse(tmp)?
                    && tmp.is_dir()
                    && e.pending_identity.as_ref() == Some(&identity(tmp)?)
                    && fs::read_dir(tmp)?.next().is_none();
                if matches_entry(&scratch, false)? || empty_backing {
                    // No recursion, including for owned scratch directories.
                    fs::remove_dir(tmp)?;
                } else {
                    refused.push(tmp.display().to_string());
                    continue;
                }
            } else {
                refused.push(tmp.display().to_string());
                continue;
            }
        }
        if !exists(&e.path)? {
            m.entries[i].removed = true;
            save_manifest(paths, &m)?;
            continue;
        }
        let unfinished_junction = e.kind == Kind::Junction
            && !e.done
            && !reparse(&e.path)?
            && e.path.is_dir()
            && e.identity.as_ref() == Some(&identity(&e.path)?)
            && fs::read_dir(&e.path)?.next().is_none();
        if !matches_entry(e, force)? && !unfinished_junction {
            refused.push(e.path.display().to_string());
            continue;
        }
        match e.kind {
            Kind::Directory => {
                // remove_dir never recurses and cannot remove sessions or unknown content.
                if fs::read_dir(&e.path)?.next().is_some() {
                    report.warnings.push(format!(
                        "비어 있지 않아 보존합니다 (sessions 포함): {}",
                        e.path.display()
                    ));
                    continue;
                }
                fs::remove_dir(&e.path)?;
            }
            Kind::Junction => fs::remove_dir(&e.path)?,
            Kind::File | Kind::Hardlink => fs::remove_file(&e.path)?,
        }
        m.entries[i].removed = true;
        save_manifest(paths, &m)?;
    }
    if !m.claude_restored {
        let current = hash_file(&m.claude)?;
        if current == m.claude_before {
            m.claude_restored = true;
        } else if current == m.claude_after
            || (force && Some(identity(&m.claude)?) == m.claude_identity && !reparse(&m.claude)?)
        {
            // Exact restore only while unchanged. Forced cleanup preserves unrelated keys.
            if current == m.claude_after {
                restore_exact(&m.claude, &m.claude_original)?;
            } else {
                let original = unprotect(&m.claude_original)?;
                let restored = restore_claude_env_text(&original, &read_text(&m.claude)?)?;
                atomic_preserved(&m.claude, restored.as_bytes())?;
            }
            m.claude_restored = true;
        } else {
            refused.push(m.claude.display().to_string());
        }
        save_manifest(paths, &m)?;
    }
    if !m.optional_restored {
        if let Some(a) = &m.autostart {
            restore_autostart(&a.before, a.before_type)?;
        }
        for task in &m.tasks {
            let current =
                task_enabled(&task.name).context("CPA 예약 작업 상태를 확인할 수 없습니다")?;
            if current != task.was_enabled && current != task.after_enabled && !force {
                bail!("CPA 예약 작업 상태가 변경되었습니다. journal을 보존합니다");
            }
        }
        restore_cpa_tasks(&m.tasks)?;
        m.optional_restored = true;
        save_manifest(paths, &m)?;
    }
    if !refused.is_empty() {
        bail!(
            "변경/identity 불일치로 보존했습니다: {}. journal을 보존합니다",
            refused.join(", ")
        );
    }
    if m.entries.iter().any(|e| !e.removed) {
        m.retained = true;
        save_manifest(paths, &m)?;
    } else {
        // Decision first: a leftover side file must never outlive its journal.
        remove_decision(&paths.journal())?;
        fs::remove_file(paths.journal())?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn r17_incomplete_wire_resume_honors_current_autostart_opt_out() {
        use crate::platform::autostart;
        autostart::set_fake(None);
        let (_dir, p) = fixture();
        let options = opts(Some(CodexMode::Dedicated));
        INTERRUPT.with(|slot| {
            *slot.borrow_mut() = Some((p.codex_qb_home.join("config.toml"), "after-publish"));
        });
        assert!(wire_with_options(&p, true, options).is_err());
        let pending = manifest(&p);
        assert_ne!(pending.install_completed, Some(true));
        assert!(pending.autostart.is_some());
        let tasks = serde_json::to_value(&pending.tasks).unwrap();
        let foreign = "\"C:\\sample-tools\\another-tray.exe\"";
        autostart::set_fake(Some((foreign.into(), REG_SZ.0)));
        let opt_out = WireOptions {
            autostart: false,
            ..options
        };
        let journal = fs::read(p.journal()).unwrap();
        wire_with_options(&p, false, opt_out).unwrap();
        assert_eq!(fs::read(p.journal()).unwrap(), journal);
        wire_with_options(&p, true, opt_out).unwrap();
        let completed = manifest(&p);
        assert_eq!(completed.install_completed, Some(true));
        assert!(completed.autostart.is_none());
        assert_eq!(serde_json::to_value(&completed.tasks).unwrap(), tasks);
        assert_eq!(autostart::read().unwrap().0.as_deref(), Some(foreign));
        assert_eq!(autostart::fake_writes(), 0);
        autostart::set_fake(None);
    }
    #[test]
    fn r17_completed_wire_registers_by_default_and_opt_out_preserves_foreign_value() {
        use crate::platform::autostart;
        autostart::set_fake(None);
        let (_dir, p) = fixture();
        let options = opts(Some(CodexMode::Dedicated));
        let preview = wire_with_options(&p, false, options).unwrap();
        assert!(
            preview
                .summary
                .iter()
                .any(|s| s.contains("로그인 자동 시작"))
        );
        assert_eq!(autostart::read().unwrap().0, None);
        assert_eq!(autostart::fake_writes(), 0);
        wire_with_options(&p, true, options).unwrap();
        assert_eq!(
            autostart::read().unwrap().0,
            Some(tray_autostart_command().unwrap())
        );
        let writes = autostart::fake_writes();
        wire_with_options(&p, true, options).unwrap();
        assert_eq!(autostart::fake_writes(), writes);
        autostart::set_fake(None);
        wire_with_options(&p, true, options).unwrap();
        assert_eq!(
            autostart::read().unwrap().0,
            Some(tray_autostart_command().unwrap())
        );
        let foreign = "\"C:\\sample-tools\\another-tray.exe\"";
        autostart::set_fake(Some((foreign.into(), REG_SZ.0)));
        let opt_out = WireOptions {
            autostart: false,
            ..options
        };
        wire_with_options(&p, true, opt_out).unwrap();
        assert_eq!(autostart::read().unwrap().0.as_deref(), Some(foreign));
        assert_eq!(autostart::fake_writes(), 0);
        super::super::unwire(&p, true, false).unwrap();
        assert_eq!(autostart::read().unwrap().0.as_deref(), Some(foreign));
        autostart::set_fake(None);
    }
    // Synthetic only; the coordinator runs Cargo for this independently owned task.
    fn r12_remove_image_home(p: &CutoverPaths) {
        let mut m = manifest(p);
        let home = m.image_home.take().unwrap();
        for e in m.entries.iter().rev().filter(|e| e.path.starts_with(&home)) {
            match e.kind {
                Kind::Directory | Kind::Junction => fs::remove_dir(&e.path).unwrap(),
                Kind::File | Kind::Hardlink => fs::remove_file(&e.path).unwrap(),
            }
        }
        m.entries.retain(|e| !e.path.starts_with(&home));
        let mut old = serde_json::to_value(&m).unwrap();
        old.as_object_mut().unwrap().remove("image_home");
        atomic_json(&p.journal(), &old).unwrap();
    }

    #[test]
    fn r12_image_feature_overrides_inherited_false_without_changing_q() {
        for features in [
            "[features]\nimage_generation = false\nkeep_feature = false\n",
            "features = { image_generation = false, keep_feature = false }\n",
            "features = {}\n",
        ] {
            let (_dir, p) = fixture();
            // Keep source tables after root inline settings.
            let source = fs::read_to_string(&p.codex_config).unwrap();
            let source = if features.starts_with("[") {
                format!("{source}\n{features}")
            } else {
                format!("{features}{source}")
            };
            fs::write(&p.codex_config, &source).unwrap();
            let expected_q = config_bytes(&p, WireOptions::default().data_port).unwrap();
            run(&p, true, Some(CodexMode::Dedicated)).unwrap();
            assert_eq!(
                fs::read(p.codex_qb_home.join("config.toml")).unwrap(),
                expected_q
            );
            assert_eq!(fs::read_to_string(&p.codex_config).unwrap(), source);
            let m = manifest(&p);
            let qi = m.image_home.as_ref().unwrap().join("config.toml");
            let bytes = fs::read(&qi).unwrap();
            image_home::validate_config(&m, &bytes).unwrap();
            let mut doc = std::str::from_utf8(&bytes)
                .unwrap()
                .parse::<DocumentMut>()
                .unwrap();
            assert_eq!(doc["features"]["image_generation"].as_bool(), Some(true));
            if features.contains("keep_feature") {
                assert_eq!(doc["features"]["keep_feature"].as_bool(), Some(false));
            }
            let q = std::str::from_utf8(&expected_q)
                .unwrap()
                .parse::<DocumentMut>()
                .unwrap();
            assert_ne!(
                q["features"]
                    .get("image_generation")
                    .and_then(toml_edit::Item::as_bool),
                Some(true)
            );
            for replacement in [Some(false), None] {
                if let Some(value) = replacement {
                    doc["features"]["image_generation"] = toml_edit::value(value);
                } else {
                    doc["features"]
                        .as_table_like_mut()
                        .unwrap()
                        .remove("image_generation");
                }
                assert!(image_home::validate_config(&m, doc.to_string().as_bytes()).is_err());
            }
        }
    }

    #[test]
    fn r12_image_config_replaces_inherited_provider_auth_with_env_name_only() {
        let (_dir, p) = fixture();
        let q = config_bytes(&p, 10280).unwrap();
        let mut doc = std::str::from_utf8(&q)
            .unwrap()
            .parse::<DocumentMut>()
            .unwrap();
        doc["model_providers"]["qb"]["experimental_bearer_token"] = toml_edit::value(KEY);
        doc["model_providers"]["qb"]["http_headers"]["Authorization"] = toml_edit::value(KEY);
        let input = doc.to_string();
        let result = image_home::config_bytes(input.as_bytes(), &p.codex_qb_home).unwrap();
        let text = std::str::from_utf8(&result).unwrap();
        assert!(!text.contains(KEY));
        assert!(!text.contains("experimental_bearer_token"));
        assert!(text.contains("QB_IMAGE_CLIENT_KEY"));
        let image = text.parse::<DocumentMut>().unwrap();
        assert_eq!(
            image["model_providers"]["qb"]["http_headers"]
                .as_table_like()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(doc.to_string(), input);
        assert_eq!(
            doc.get("model_provider")
                .and_then(toml_edit::Item::as_str)
                .unwrap_or("openai"),
            "openai"
        );
    }

    #[test]
    fn r12_image_fresh_wire_config_sharing_idempotence_and_unwire() {
        let (_dir, p) = fixture();
        let sources = snapshot(&p);
        run(&p, true, Some(CodexMode::Dedicated)).unwrap();
        let m = manifest(&p);
        let home = image_home::path(&p.codex_qb_home).unwrap();
        assert_eq!(m.image_home.as_ref(), Some(&home));
        let metadata: Value = serde_json::from_slice(&fs::read(p.journal()).unwrap()).unwrap();
        assert_eq!(
            PathBuf::from(metadata["image_home"].as_str().unwrap()),
            home
        );
        let q = fs::read(p.codex_qb_home.join("config.toml")).unwrap();
        let q_doc = std::str::from_utf8(&q)
            .unwrap()
            .parse::<DocumentMut>()
            .unwrap();
        assert_eq!(
            q_doc
                .get("model_provider")
                .and_then(toml_edit::Item::as_str)
                .unwrap_or("openai"),
            "openai"
        );
        let q_auth = fs::read(p.codex_qb_home.join("auth.json")).unwrap();
        let q_id = identity(&p.codex_qb_home.join("config.toml")).unwrap();
        let bytes = fs::read(home.join("config.toml")).unwrap();
        image_home::validate_config(&m, &bytes).unwrap();
        let doc = std::str::from_utf8(&bytes)
            .unwrap()
            .parse::<DocumentMut>()
            .unwrap();
        let provider = &doc["model_providers"]["qb"];
        assert_eq!(doc["model_provider"].as_str(), Some("qb"));
        assert_eq!(provider["name"].as_str(), Some("OpenAI"));
        assert_eq!(provider["wire_api"].as_str(), Some("responses"));
        assert_eq!(provider["env_key"].as_str(), Some("QB_IMAGE_CLIENT_KEY"));
        assert_eq!(provider["supports_websockets"].as_bool(), Some(true));
        assert_eq!(provider["requires_openai_auth"].as_bool(), Some(false));
        assert_eq!(
            provider["http_headers"]["x-openai-actor-authorization"].as_str(),
            Some("qb-local")
        );
        assert_eq!(
            provider["capabilities"]["remote_compaction"].as_str(),
            Some("v2")
        );
        assert_eq!(
            provider["base_url"].as_str(),
            doc["openai_base_url"].as_str()
        );
        assert!(!std::str::from_utf8(&bytes).unwrap().contains(KEY));
        assert!(!home.join("auth.json").exists());
        assert_eq!(
            identity(&home.join("AGENTS.md")).unwrap(),
            identity(&p.codex_config.parent().unwrap().join("AGENTS.md")).unwrap()
        );
        assert!(home.join("skills/source-marker").is_file());
        let journal = fs::read(p.journal()).unwrap();
        assert!(
            run(&p, true, Some(CodexMode::Dedicated))
                .unwrap()
                .changed
                .is_empty()
        );
        assert_eq!(fs::read(p.journal()).unwrap(), journal);
        assert_eq!(fs::read(p.codex_qb_home.join("config.toml")).unwrap(), q);
        assert_eq!(
            identity(&p.codex_qb_home.join("config.toml")).unwrap(),
            q_id
        );
        assert_eq!(fs::read(p.codex_qb_home.join("auth.json")).unwrap(), q_auth);
        super::unwire(&p, true, false).unwrap();
        assert!(!home.exists());
        assert_eq!(snapshot(&p), sources);
    }

    #[test]
    fn r12_image_legacy_schema3_upgrade_uses_current_q_without_rewriting_it() {
        let (_dir, p) = fixture();
        run(&p, true, Some(CodexMode::Dedicated)).unwrap();
        r12_remove_image_home(&p);
        let config = p.codex_qb_home.join("config.toml");
        let current = format!(
            "r12_current_setting = 'current-Q'\n{}",
            fs::read_to_string(&config).unwrap()
        );
        atomic_bytes(&config, current.as_bytes()).unwrap();
        let q_id = identity(&config).unwrap();
        // Upgrade must not regenerate from the real/default source config.
        fs::write(&p.codex_config, "invalid source TOML [").unwrap();
        let journal = fs::read(p.journal()).unwrap();
        let home = image_home::path(&p.codex_qb_home).unwrap();
        assert!(
            !run(&p, false, Some(CodexMode::Dedicated))
                .unwrap()
                .changed
                .is_empty()
        );
        assert!(!home.exists());
        assert_eq!(fs::read(p.journal()).unwrap(), journal);
        run(&p, true, Some(CodexMode::Dedicated)).unwrap();
        assert_eq!(fs::read(&config).unwrap(), current.as_bytes());
        assert_eq!(identity(&config).unwrap(), q_id);
        let qi = fs::read_to_string(home.join("config.toml")).unwrap();
        assert_eq!(
            qi.parse::<DocumentMut>().unwrap()["r12_current_setting"].as_str(),
            Some("current-Q")
        );
        let journal = fs::read(p.journal()).unwrap();
        assert!(
            run(&p, true, Some(CodexMode::Dedicated))
                .unwrap()
                .changed
                .is_empty()
        );
        assert_eq!(fs::read(p.journal()).unwrap(), journal);
        for force in [false, true] {
            assert!(super::unwire(&p, true, force).is_err());
            assert_eq!(fs::read(&config).unwrap(), current.as_bytes());
            assert_eq!(identity(&config).unwrap(), q_id);
        }
        assert!(p.journal().exists());
        assert!(!home.exists());
    }

    #[test]
    fn r12_image_collision_and_unknown_journal_paths_are_refused() {
        for legacy in [false, true] {
            let (_dir, p) = fixture();
            if legacy {
                run(&p, true, Some(CodexMode::Dedicated)).unwrap();
                r12_remove_image_home(&p);
            }
            let home = image_home::path(&p.codex_qb_home).unwrap();
            fs::create_dir_all(&home).unwrap();
            fs::write(home.join("unknown"), "keep").unwrap();
            let journal = fs::read(p.journal()).ok();
            for apply in [false, true] {
                assert!(run(&p, apply, Some(CodexMode::Dedicated)).is_err());
                assert_eq!(fs::read(p.journal()).ok(), journal);
                assert_eq!(fs::read_to_string(home.join("unknown")).unwrap(), "keep");
            }
        }
        let (_dir, p) = fixture();
        run(&p, true, Some(CodexMode::Dedicated)).unwrap();
        let mut m = manifest(&p);
        let home = m.image_home.clone().unwrap();
        for name in ["auth.json", "unknown-owned.txt"] {
            m.entries.push(
                new_entry(home.join(name), Kind::File, None, Some(b"unknown"), true).unwrap(),
            );
            assert!(validate_manifest(&p, &m).is_err());
            m.entries.pop();
        }
        let config = home.join("config.toml");
        fs::write(&config, "unknown edited owned config").unwrap();
        let journal = fs::read(p.journal()).unwrap();
        assert!(run(&p, true, Some(CodexMode::Dedicated)).is_err());
        assert_eq!(fs::read(p.journal()).unwrap(), journal);
        assert_eq!(
            fs::read_to_string(config).unwrap(),
            "unknown edited owned config"
        );
    }

    #[test]
    fn r12_image_creation_interrupt_recovers_for_fresh_and_legacy_wire() {
        for legacy in [false, true] {
            for (name, recover) in [
                ("qb-images", true),
                ("config.toml", true),
                ("config.toml", false),
            ] {
                let (_dir, p) = fixture();
                if legacy {
                    run(&p, true, Some(CodexMode::Dedicated)).unwrap();
                    r12_remove_image_home(&p);
                }
                let home = image_home::path(&p.codex_qb_home).unwrap();
                let boundary = if name == "qb-images" {
                    home.clone()
                } else {
                    home.join(name)
                };
                INTERRUPT.with(|slot| *slot.borrow_mut() = Some((boundary, "after-publish")));
                assert!(run(&p, true, Some(CodexMode::Dedicated)).is_err());
                assert!(manifest(&p).image_home.is_some());
                if recover {
                    run(&p, true, Some(CodexMode::Dedicated)).unwrap();
                    let m = manifest(&p);
                    assert!(m.entries.iter().all(|e| e.done));
                    image_home::validate_config(&m, &fs::read(home.join("config.toml")).unwrap())
                        .unwrap();
                }
                super::unwire(&p, true, false).unwrap();
                assert!(!home.exists());
            }
        }
    }

    struct R12ResetOptionalMutations;
    impl Drop for R12ResetOptionalMutations {
        fn drop(&mut self) {
            OPTIONAL_MUTATIONS.with(|slot| *slot.borrow_mut() = None);
        }
    }

    fn r12_fake_recorded_actions(m: &mut Manifest) -> OptionalMutationState {
        m.autostart = Some(OptionalActionJournal {
            before: Original {
                present: false,
                value: None,
            },
            before_type: 1,
            after: "synthetic-recorded-autostart".into(),
            after_type: 1,
        });
        m.tasks = vec![TaskJournal {
            name: "cliproxyapi-proxy".into(),
            was_enabled: true,
            after_enabled: false,
        }];
        OptionalMutationState {
            autostart: "synthetic-user-changed-autostart".into(),
            tasks: [("cliproxyapi-proxy".into(), true)].into_iter().collect(),
            calls: 0,
        }
    }

    #[test]
    fn r12_legacy_markerless_image_extension_recovers_without_optional_replay_or_q_adoption() {
        let (_dir, p) = fixture();
        run(&p, true, Some(CodexMode::Dedicated)).unwrap();
        r12_remove_image_home(&p);
        let mut m = manifest(&p);
        m.install_completed = None;
        let initial = r12_fake_recorded_actions(&mut m);
        atomic_json(&p.journal(), &m).unwrap();
        let raw: Value = serde_json::from_slice(&fs::read(p.journal()).unwrap()).unwrap();
        assert!(raw.get("install_completed").is_none());
        assert!(raw.get("image_home").is_none());
        let q_config = p.codex_qb_home.join("config.toml");
        let q_anchor =
            serde_json::to_value(m.entries.iter().find(|e| e.path == q_config).unwrap()).unwrap();
        let text = format!(
            "r12_q_only = 'preserve'\n{}",
            fs::read_to_string(&q_config).unwrap()
        );
        atomic_bytes(&q_config, text.as_bytes()).unwrap();
        let q_identity = identity(&q_config).unwrap();
        let _reset = R12ResetOptionalMutations;
        OPTIONAL_MUTATIONS.with(|slot| *slot.borrow_mut() = Some(initial.clone()));
        let home = image_home::path(&p.codex_qb_home).unwrap();
        INTERRUPT.with(|slot| *slot.borrow_mut() = Some((home.clone(), "after-publish")));
        assert!(run(&p, true, Some(CodexMode::Dedicated)).is_err());
        let pending = manifest(&p);
        assert!(pending.image_install_pending);
        assert_eq!(pending.install_completed, Some(false));
        assert!(!completed_install(&pending).unwrap());
        OPTIONAL_MUTATIONS.with(|slot| assert_eq!(slot.borrow().as_ref(), Some(&initial)));
        let journal = fs::read(p.journal()).unwrap();
        run(&p, false, Some(CodexMode::Dedicated)).unwrap();
        assert_eq!(fs::read(p.journal()).unwrap(), journal);
        run(&p, true, Some(CodexMode::Dedicated)).unwrap();
        let complete = manifest(&p);
        assert!(!complete.image_install_pending);
        assert_eq!(complete.install_completed, Some(true));
        assert!(complete.entries.iter().all(|e| e.done));
        assert_eq!(
            serde_json::to_value(
                complete
                    .entries
                    .iter()
                    .find(|e| e.path == q_config)
                    .unwrap()
            )
            .unwrap(),
            q_anchor
        );
        assert_eq!(identity(&q_config).unwrap(), q_identity);
        assert_eq!(fs::read(&q_config).unwrap(), text.as_bytes());
        assert!(home.join("config.toml").is_file());
        OPTIONAL_MUTATIONS.with(|slot| assert_eq!(slot.borrow().as_ref(), Some(&initial)));
    }

    #[test]
    fn r12_qi_atomic_save_merges_local_trust_without_adopting_noop_replacement() {
        for force in [false, true] {
            let (_dir, p) = fixture();
            r32_run(&p, true, false).unwrap();
            let path = image_home::path(&p.codex_qb_home)
                .unwrap()
                .join("config.toml");
            let text = format!(
                "{}\n[projects.'C:\\synthetic\\qi-local']\ntrust_level = 'trusted'\n",
                fs::read_to_string(&path).unwrap()
            );
            atomic_bytes(&path, text.as_bytes()).unwrap();
            let replacement = identity(&path).unwrap();
            let journal = fs::read(p.journal()).unwrap();
            for apply in [false, true] {
                assert!(r32_run(&p, apply, force).unwrap().changed.is_empty());
                assert_eq!(fs::read(p.journal()).unwrap(), journal);
                assert_eq!(fs::read(&path).unwrap(), text.as_bytes());
                assert_eq!(identity(&path).unwrap(), replacement);
            }
            // Observation alone never makes a client replacement deletable.
            assert!(super::unwire(&p, true, force).is_err());
            assert_eq!(fs::read(&path).unwrap(), text.as_bytes());
            assert_eq!(identity(&path).unwrap(), replacement);
            assert!(p.journal().exists());
        }
        let (_dir, p) = fixture();
        run(&p, true, Some(CodexMode::Dedicated)).unwrap();
        let q = p.codex_qb_home.join("config.toml");
        let qi = image_home::path(&p.codex_qb_home)
            .unwrap()
            .join("config.toml");
        let current = format!(
            "qi_local = 'keep'\n{}\n[projects.'C:\\synthetic\\qi-merge']\ntrust_level = 'trusted'\n",
            fs::read_to_string(&qi).unwrap()
        );
        atomic_bytes(&qi, current.as_bytes()).unwrap();
        let q_current = format!(
            "q_current = 'propagate'\n{}\n[projects.'C:\\synthetic\\shared-from-q']\ntrust_level = 'trusted'\n",
            fs::read_to_string(&q).unwrap()
        );
        atomic_bytes(&q, q_current.as_bytes()).unwrap();
        let report = run(&p, true, Some(CodexMode::Dedicated)).unwrap();
        assert_eq!(report.changed, vec![qi.display().to_string()]);
        let merged = fs::read_to_string(&qi)
            .unwrap()
            .parse::<DocumentMut>()
            .unwrap();
        assert_eq!(merged["qi_local"].as_str(), Some("keep"));
        assert_eq!(merged["q_current"].as_str(), Some("propagate"));
        assert_eq!(
            merged["projects"]["C:\\synthetic\\shared-from-q"]["trust_level"].as_str(),
            Some("trusted")
        );
        assert_eq!(
            merged["projects"]["C:\\synthetic\\qi-merge"]["trust_level"].as_str(),
            Some("trusted")
        );
        assert_eq!(fs::read(&q).unwrap(), q_current.as_bytes());
        assert!(
            run(&p, true, Some(CodexMode::Dedicated))
                .unwrap()
                .changed
                .is_empty()
        );
        // A later inherited deletion must not become a permanent Qi-local edit.
        let mut updated = q_current.parse::<DocumentMut>().unwrap();
        updated.remove("q_current");
        updated.remove("projects");
        atomic_bytes(&q, updated.to_string().as_bytes()).unwrap();
        run(&p, true, Some(CodexMode::Dedicated)).unwrap();
        let merged = fs::read_to_string(&qi)
            .unwrap()
            .parse::<DocumentMut>()
            .unwrap();
        assert!(merged.get("q_current").is_none());
        assert!(
            merged["projects"]
                .get("C:\\synthetic\\shared-from-q")
                .is_none()
        );
        assert_eq!(merged["qi_local"].as_str(), Some("keep"));
        assert_eq!(
            merged["projects"]["C:\\synthetic\\qi-merge"]["trust_level"].as_str(),
            Some("trusted")
        );
    }

    #[test]
    fn r12_qi_atomic_save_with_changed_controlled_provider_is_refused() {
        let (_dir, p) = fixture();
        r32_run(&p, true, false).unwrap();
        let path = image_home::path(&p.codex_qb_home)
            .unwrap()
            .join("config.toml");
        let mut doc = fs::read_to_string(&path)
            .unwrap()
            .parse::<DocumentMut>()
            .unwrap();
        doc["model_providers"]["qb"]["base_url"] = toml_edit::value("https://example.invalid/v1");
        let current = doc.to_string();
        atomic_bytes(&path, current.as_bytes()).unwrap();
        let journal = fs::read(p.journal()).unwrap();
        for force in [false, true] {
            for apply in [false, true] {
                assert!(r32_run(&p, apply, force).is_err());
                assert_eq!(fs::read(p.journal()).unwrap(), journal);
                assert_eq!(fs::read(&path).unwrap(), current.as_bytes());
            }
        }
    }

    #[test]
    fn r12_preimage_partial_install_finishes_qi_migration_in_one_apply() {
        for legacy_marker in [false, true] {
            let (_dir, p) = fixture();
            run(&p, true, Some(CodexMode::Dedicated)).unwrap();
            r12_remove_image_home(&p);
            let mut m = manifest(&p);
            let path = p.npm_dir.join("codex-qb.cmd");
            let entry = m.entries.iter_mut().find(|e| e.path == path).unwrap();
            fs::remove_file(&path).unwrap();
            entry.done = false;
            entry.identity = None;
            entry.pending = None;
            entry.pending_identity = None;
            m.install_completed = if legacy_marker { None } else { Some(false) };
            let initial = r12_fake_recorded_actions(&mut m);
            atomic_json(&p.journal(), &m).unwrap();
            let _reset = R12ResetOptionalMutations;
            OPTIONAL_MUTATIONS.with(|slot| *slot.borrow_mut() = Some(initial));
            let home = image_home::path(&p.codex_qb_home).unwrap();
            assert!(!home.exists());
            // A single call recovers the old object and publishes all Qi objects.
            run(&p, true, Some(CodexMode::Dedicated)).unwrap();
            let after = manifest(&p);
            assert_eq!(after.image_home, Some(home.clone()));
            assert!(!after.image_install_pending);
            assert_eq!(after.install_completed, Some(true));
            assert!(after.entries.iter().all(|e| e.done));
            assert!(path.is_file());
            assert!(home.join("config.toml").is_file());
            OPTIONAL_MUTATIONS.with(|slot| {
                let state = slot.borrow();
                let state = state.as_ref().unwrap();
                assert_eq!(state.calls, 2); // Original actions execute once each.
                assert_eq!(state.autostart, "synthetic-recorded-autostart");
                assert!(!state.tasks["cliproxyapi-proxy"]);
            });
        }
    }

    // Synthetic preparation only: these tests have NOT been executed.
    #[test]
    fn r32_codex_title_merge_preserves_unknown_keys_comments_and_inline_tables() {
        for input in [
            "# current dedicated config\nmodel = 'keep'\n",
            "# current dedicated config\nmodel = 'keep'\n[tui]\n# keep this comment\nnotifications = false\nterminal_title = ['model'] # title comment\n",
            "# current dedicated config\nmodel = 'keep'\ntui = { notifications = false, terminal_title = ['model'] }\n",
        ] {
            let result = dedicated_codex_title_bytes(input.as_bytes()).unwrap();
            let text = std::str::from_utf8(&result).unwrap();
            let doc: DocumentMut = text.parse().unwrap();
            assert_eq!(doc["model"].as_str(), Some("keep"));
            assert!(doc["tui"]["terminal_title"].as_array().unwrap().is_empty());
            assert!(text.contains("# current dedicated config"));
            if input.contains("notifications") {
                assert_eq!(doc["tui"]["notifications"].as_bool(), Some(false));
            }
            for comment in ["# keep this comment", "# title comment"] {
                if input.contains(comment) {
                    assert!(text.contains(comment));
                }
            }
            assert_eq!(dedicated_codex_title_bytes(&result).unwrap(), result);
        }
        let already = b"\xef\xbb\xbf[tui]\r\nterminal_title = [ ] # untouched\r\n";
        assert_eq!(dedicated_codex_title_bytes(already).unwrap(), already);
        let bom = b"\xef\xbb\xbf[tui]\nnotifications = false\n";
        assert!(
            dedicated_codex_title_bytes(bom)
                .unwrap()
                .starts_with(b"\xef\xbb\xbf")
        );
        for invalid in [
            "tui = false",
            "tui = []",
            "not TOML = [",
            "tui = 'private-do-not-print'",
        ] {
            let error = dedicated_codex_title_bytes(invalid.as_bytes()).unwrap_err();
            assert!(!error.to_string().contains("private-do-not-print"));
        }
        assert!(dedicated_codex_title_bytes(&[0xff]).is_err());
    }

    #[test]
    fn r32_claude_title_merge_preserves_current_env_and_unknown_root_values() {
        for input in [
            r#"{}"#,
            r#"{"env":{"KEEP":"unchanged","ANTHROPIC_AUTH_TOKEN":"synthetic-current-key","ANTHROPIC_CUSTOM_HEADERS":"x-existing: keep","CLAUDE_CODE_DISABLE_TERMINAL_TITLE":"0"},"permissions":{"allow":["synthetic"]},"unknown":[1,true]}"#,
        ] {
            let before: Value = serde_json::from_str(input).unwrap();
            let result = dedicated_claude_title_bytes(input.as_bytes()).unwrap();
            let after: Value = serde_json::from_slice(&result).unwrap();
            assert_eq!(after["env"]["CLAUDE_CODE_DISABLE_TERMINAL_TITLE"], "1");
            for (key, value) in before.as_object().unwrap() {
                if key == "env" {
                    for (key, value) in value.as_object().unwrap() {
                        if key != "CLAUDE_CODE_DISABLE_TERMINAL_TITLE" {
                            assert_eq!(&after["env"][key], value);
                        }
                    }
                } else {
                    assert_eq!(&after[key], value);
                }
            }
            assert_eq!(dedicated_claude_title_bytes(&result).unwrap(), result);
        }
        let already =
            b"\xef\xbb\xbf{\r\n \"env\": {\"CLAUDE_CODE_DISABLE_TERMINAL_TITLE\":\"1\"}\r\n}\r\n";
        assert_eq!(dedicated_claude_title_bytes(already).unwrap(), already);
        let result = dedicated_claude_title_bytes(b"\xef\xbb\xbf{}").unwrap();
        assert!(result.starts_with(b"\xef\xbb\xbf"));
        for invalid in [
            "[]",
            "null",
            r#"{"env":null}"#,
            r#"{"env":[]}"#,
            "private-do-not-print",
        ] {
            let error = dedicated_claude_title_bytes(invalid.as_bytes()).unwrap_err();
            assert!(!error.to_string().contains("private-do-not-print"));
        }
    }

    #[test]
    fn r32_claude_title_merge_preserves_noncanonical_bytes_and_is_idempotent() {
        let noncanonical = concat!(
            "\u{feff} \r\n{\r\n",
            "  \"nested-first\" : {\"env\":{\"CLAUDE_CODE_DISABLE_TERMINAL_TITLE\":\"nested-old\"}},\r\n",
            "\t\"env\" : { \"Z_LAST\" : [ 1,  2 ], \"CLAUDE_CODE_DISABLE_TERMINAL_TITLE\" : \"0\" , \"A_FIRST\" : \"한글\" },\r\n",
            "  \"tail\" : { \"spacing\" : true }\r\n}\r\n"
        );
        let replaced = noncanonical.replace(
            "\"CLAUDE_CODE_DISABLE_TERMINAL_TITLE\" : \"0\"",
            "\"CLAUDE_CODE_DISABLE_TERMINAL_TITLE\" : \"1\"",
        );
        let existing_env = "\u{feff}{\r\n \"z\":0,\r\n \"env\" : {\r\n  \"Z\" : 1, \"A\" : [ 2,  3 ] \r\n },\r\n \"a\":true\r\n}\r\n";
        let inserted = existing_env.replace(
            "[ 2,  3 ]",
            "[ 2,  3 ],\"CLAUDE_CODE_DISABLE_TERMINAL_TITLE\":\"1\"",
        );
        for (input, expected) in [
            (noncanonical, replaced.as_str()),
            (existing_env, inserted.as_str()),
            (
                " \r\n{ \"z\" : [ 1, 2 ], \"a\" : false \r\n}\r\n",
                " \r\n{ \"z\" : [ 1, 2 ], \"a\" : false,\"env\":{\"CLAUDE_CODE_DISABLE_TERMINAL_TITLE\":\"1\"} \r\n}\r\n",
            ),
            (
                "\u{feff}{ \"env\" : { \r\n\t } , \"last\":true }\r\n",
                "\u{feff}{ \"env\" : {\"CLAUDE_CODE_DISABLE_TERMINAL_TITLE\":\"1\" \r\n\t } , \"last\":true }\r\n",
            ),
            (
                "\u{feff}{ \r\n\t }\r\n",
                "\u{feff}{\"env\":{\"CLAUDE_CODE_DISABLE_TERMINAL_TITLE\":\"1\"} \r\n\t }\r\n",
            ),
            (
                r#"{ "before": {"CLAUDE_CODE_DISABLE_TERMINAL_TITLE":"nested"}, "env" : { "CLAUDE_CODE_DISABLE_TERMINAL_TITLE" : [ false, { "keep":true } ] , "tail" : 1 } }"#,
                r#"{ "before": {"CLAUDE_CODE_DISABLE_TERMINAL_TITLE":"nested"}, "env" : { "CLAUDE_CODE_DISABLE_TERMINAL_TITLE" : "1" , "tail" : 1 } }"#,
            ),
            (
                r#"{ "\u0065nv" : { "\u0043LAUDE_CODE_DISABLE_TERMINAL_TITLE" : false }, "last":null }"#,
                r#"{ "\u0065nv" : { "\u0043LAUDE_CODE_DISABLE_TERMINAL_TITLE" : "1" }, "last":null }"#,
            ),
        ] {
            let result = dedicated_claude_title_bytes(input.as_bytes()).unwrap();
            assert_eq!(
                result,
                expected.as_bytes(),
                "unrelated settings bytes changed"
            );
            assert_eq!(dedicated_claude_title_bytes(&result).unwrap(), result);
        }
    }

    #[test]
    fn r81_codex_launcher_validates_helper_and_preserves_dispatch_quoting() {
        let helper = Path::new(r"C:\synthetic bin (x)\quota-baton.exe");
        let script = String::from_utf8(launcher_with_helper(helper).unwrap()).unwrap();
        assert!(script.contains(&format!(
            "\"{}\" launch-client --client codex --command \"%APPDATA%\\npm\\codex.cmd\" -- %*\r\n",
            helper.display()
        )));
        assert!(!script.contains("--settings"));
        assert!(!script.contains("/s /c"));
        assert!(!script.contains("call "));
        for helper in [
            "relative.exe",
            r"C:\safe\..\quota-baton.exe",
            r"C:\bad%name\qb.exe",
            r"C:\bad!name\qb.exe",
            r"C:\bad^name\qb.exe",
            r"C:\bad&name\qb.exe",
            r"C:\bad|name\qb.exe",
            r"C:\bad<name\qb.exe",
            r"C:\bad>name\qb.exe",
            r#"C:\bad"name\qb.exe"#,
            concat!(r"C:\bad", "\n", r"name\qb.exe"),
        ] {
            assert!(
                launcher_with_helper(Path::new(helper)).is_err(),
                "accepted {helper:?}"
            );
        }
    }

    #[test]
    fn r32_launcher_bytes_scope_delayed_expansion_and_capture_exit_before_restore() {
        let codex = String::from_utf8(launcher().unwrap()).unwrap();
        let claude =
            String::from_utf8(claude_launcher(Path::new(r"C:\synthetic bin\claude.cmd")).unwrap())
                .unwrap();
        for (script, client) in [(&codex, "codex"), (&claude, "claude")] {
            assert!(script.starts_with("@echo off\r\nsetlocal DisableDelayedExpansion\r\n"));
            assert!(script.contains("for /f \"tokens=2 delims=:\" %%P in ('chcp')"));
            assert!(script.contains("for %%I in (.) do set \"QB_LAUNCHER_FOLDER=%%~nxI\"\r\n"));
            assert!(script.contains(&format!(
                "setlocal EnableDelayedExpansion\r\ntitle {client}-qb · !QB_LAUNCHER_FOLDER!\r\nendlocal\r\n"
            )));
            let dispatch = if client == "codex" {
                assert!(!script.contains("/s /c"));
                script
                    .find(&format!(
                        "\"{}\" launch-client --client codex",
                        std::env::current_exe().unwrap().display()
                    ))
                    .unwrap()
            } else {
                script
                    .find("\"%SystemRoot%\\System32\\cmd.exe\" /d /v:off /s /c ^\"\"")
                    .unwrap()
            };
            assert!(script.find("chcp 65001 >nul").unwrap() < script.find("title ").unwrap());
            assert!(script.find("endlocal\r\n").unwrap() < dispatch);
            let forwarded = if client == "codex" {
                " %*\r\n"
            } else {
                " %*^\"\r\n"
            };
            assert!(script[dispatch..].contains(&format!("{forwarded}set \"QB_EXIT=%errorlevel%\"\r\nchcp %QB_CODEPAGE% >nul\r\nendlocal & exit /b %QB_EXIT%\r\n")));
            assert!(
                script
                    .as_bytes()
                    .windows(2)
                    .all(|pair| pair[1] != b'\n' || pair[0] == b'\r')
            );
        }
        assert!(codex.contains("set \"CODEX_HOME=%USERPROFILE%\\.codex-acct\\qb\"\r\n"));
        assert!(codex.contains(
            "launch-client --client codex --command \"%APPDATA%\\npm\\codex.cmd\" -- %*"
        ));
        assert!(!codex.contains("--settings"));
        assert!(claude.contains("launch-client --command"));
        assert!(claude.contains("--settings \"%USERPROFILE%\\.claude-qb\\settings.json\" -- %*"));
        // Opt-in coordinator fixture: exercise the actual generated payloads in
        // separate hidden consoles, without adding a product capture command.
        if let Some(out) = std::env::var_os("QB_R32_NATIVE_OUT") {
            let out = PathBuf::from(out);
            let project = Path::new(env!("CARGO_MANIFEST_DIR"))
                .parent()
                .unwrap()
                .parent()
                .unwrap();
            let canonical = out.canonicalize().unwrap();
            assert!(canonical.starts_with(project.canonicalize().unwrap()));
            assert!(canonical.components().any(|c| c.as_os_str() == ".sandbox"));
            fs::write(
                out.join("codex-qb.cmd"),
                launcher_with_helper(&project.join("target/debug/quota-baton.exe")).unwrap(),
            )
            .unwrap();
            fs::write(
                out.join("claude-qb.cmd"),
                claude_launcher_with_helper(
                    &out.join("fake-claude.cmd"),
                    &project.join("target/debug/quota-baton.exe"),
                )
                .unwrap(),
            )
            .unwrap();
            fs::write(
                out.join("claude-qb-exe.cmd"),
                claude_launcher_with_helper(
                    &project.join("target").join("debug").join("r32-capture.exe"),
                    &project.join("target/debug/quota-baton.exe"),
                )
                .unwrap(),
            )
            .unwrap();
        }
    }

    #[test]
    fn r32_default_modes_do_not_add_dedicated_title_settings() {
        let (_dir, p) = fixture();
        fs::write(
            &p.codex_auth,
            r#"{"auth_mode":"apikey","OPENAI_API_KEY":"synthetic-old"}"#,
        )
        .unwrap();
        let before = snapshot(&p);
        let report = claude_run(&p, false, CodexMode::Default, Some(ClaudeMode::Default)).unwrap();
        let text = output(&report);
        assert!(!text.contains("terminal_title"));
        assert!(!text.contains("CLAUDE_CODE_DISABLE_TERMINAL_TITLE"));
        assert_eq!(snapshot(&p), before);
    }

    #[test]
    fn r32_dedicated_config_and_fresh_plan_do_not_mutate_default_inputs() {
        let (_dir, p) = fixture();
        let before = snapshot(&p);
        let config = config_bytes(&p, 10200).unwrap();
        let doc: DocumentMut = std::str::from_utf8(&config).unwrap().parse().unwrap();
        assert!(doc["tui"]["terminal_title"].as_array().unwrap().is_empty());
        let report =
            claude_run(&p, false, CodexMode::Dedicated, Some(ClaudeMode::Dedicated)).unwrap();
        assert!(output(&report).contains("CLAUDE_CODE_DISABLE_TERMINAL_TITLE"));
        assert_eq!(snapshot(&p), before);
        assert!(!p.codex_qb_home.exists());
        assert!(!claude_home(&p).unwrap().exists());
    }

    #[test]
    fn r11_fresh_alias_publication_recovers_or_unwires_saved_payloads() {
        for recover in [false, true] {
            for stage in ["after-create", "after-publish"] {
                let (_dir, p) = fixture();
                let id = r11_account(&p, "fresh", false);
                r11_config(&p, &[(&id, "rh")]);
                let alias = p.npm_dir.join("codex-rh.cmd");
                INTERRUPT.with(|slot| *slot.borrow_mut() = Some((alias.clone(), stage)));
                assert!(run(&p, true, Some(CodexMode::Dedicated)).is_err());
                let pending = manifest(&p);
                assert!(!pending.alias_install_pending); // original install
                let saved = pending.entries.iter().find(|e| e.path == alias).unwrap();
                let bytes = unprotect(saved.payload.as_deref().unwrap()).unwrap();
                if recover {
                    run(&p, true, Some(CodexMode::Dedicated)).unwrap();
                    assert_eq!(fs::read(&alias).unwrap(), bytes);
                    assert_eq!(manifest(&p).install_completed, Some(true));
                }
                super::unwire(&p, true, false).unwrap();
                assert!(!alias.exists());
            }
        }
    }

    #[test]
    fn r11_pending_qi_extension_checks_alias_conflict_before_recovery_writes() {
        let (_dir, p) = fixture();
        run(&p, true, Some(CodexMode::Dedicated)).unwrap();
        r12_remove_image_home(&p);
        let id = r11_account(&p, "qi-recovery", false);
        r11_config(&p, &[(&id, "rh")]);
        let qi = image_home::path(&p.codex_qb_home).unwrap();
        INTERRUPT.with(|slot| *slot.borrow_mut() = Some((qi.clone(), "after-publish")));
        assert!(run(&p, true, Some(CodexMode::Dedicated)).is_err());
        let m = manifest(&p);
        assert!(m.image_install_pending);
        assert!(m.account_aliases.is_empty()); // ordered after Qi completes
        let alias = p.npm_dir.join("codex-rh.cmd");
        fs::write(&alias, "foreign").unwrap();
        let journal = fs::read(p.journal()).unwrap();
        for apply in [false, true] {
            assert!(run(&p, apply, Some(CodexMode::Dedicated)).is_err());
            assert_eq!(fs::read(p.journal()).unwrap(), journal);
            assert_eq!(fs::read(&alias).unwrap(), b"foreign");
        }
        fs::remove_file(&alias).unwrap();
        run(&p, true, Some(CodexMode::Dedicated)).unwrap();
        assert!(alias.exists());
        assert_eq!(manifest(&p).install_completed, Some(true));
        super::unwire(&p, true, false).unwrap();
        assert!(!alias.exists() && !qi.exists());
    }

    #[test]
    fn r11_conflicting_pending_alias_blocks_resume_and_unwire_before_any_write() {
        let (_dir, p) = fixture();
        let id = r11_account(&p, "pending", false);
        r11_config(&p, &[(&id, "rh")]);
        let alias = p.npm_dir.join("codex-rh.cmd");
        INTERRUPT.with(|slot| *slot.borrow_mut() = Some((alias.clone(), "after-create")));
        assert!(run(&p, true, Some(CodexMode::Dedicated)).is_err());
        fs::write(&alias, "foreign").unwrap();
        let journal = fs::read(p.journal()).unwrap();
        for force in [false, true] {
            let mut options = opts(Some(CodexMode::Dedicated));
            options.force = force;
            assert!(
                wire_with_task_query(&p, true, options, &|_| panic!("unrequested backend"))
                    .is_err()
            );
            assert!(super::unwire(&p, true, force).is_err());
            assert_eq!(fs::read(p.journal()).unwrap(), journal);
            assert_eq!(fs::read(&alias).unwrap(), b"foreign");
        }
    }

    #[test]
    fn r11_alias_upgrade_dispatch_and_crash_recovery_never_use_claude_launcher() {
        for stage in [
            "upgrade-before-scratch",
            "after-create",
            "upgrade-after-identity",
            "upgrade-after-replace",
            "upgrade-before-final-journal",
        ] {
            let (_dir, p) = fixture();
            let id = r11_account(&p, "upgrade", false);
            r11_config(&p, &[(&id, "rh")]);
            run(&p, true, Some(CodexMode::Dedicated)).unwrap();
            let alias = p.npm_dir.join("codex-rh.cmd");
            let mut m = manifest(&p);
            let expected = account_alias::launcher_bytes(&m.account_aliases[0]).unwrap();
            // Model a journal-owned previous launcher version, same stable ID.
            let mut old = b"rem synthetic previous version\r\n".to_vec();
            old.extend_from_slice(&expected);
            fs::write(&alias, &old).unwrap();
            let e = m.entries.iter_mut().find(|e| e.path == alias).unwrap();
            e.hash = hash_bytes(&old);
            e.payload = Some(protect(&old).unwrap());
            atomic_json(&p.journal(), &m).unwrap();
            INTERRUPT.with(|slot| *slot.borrow_mut() = Some((alias.clone(), stage)));
            assert!(
                run(&p, true, Some(CodexMode::Dedicated)).is_err(),
                "{stage}"
            );
            run(&p, true, Some(CodexMode::Dedicated)).unwrap();
            assert_eq!(fs::read(&alias).unwrap(), expected);
            assert!(manifest(&p).entries.iter().all(|e| e.upgrade.is_none()));
            super::unwire(&p, true, false).unwrap();
            assert!(!alias.exists());
        }
    }

    #[test]
    fn r11_edited_alias_refuses_all_wire_writes_and_unwire_force_keeps_identity_boundary() {
        let (_dir, p) = fixture();
        let id = r11_account(&p, "edited", false);
        r11_config(&p, &[(&id, "rh")]);
        run(&p, true, Some(CodexMode::Dedicated)).unwrap();
        let alias = p.npm_dir.join("codex-rh.cmd");
        let owned = identity(&alias).unwrap();
        fs::write(&alias, "user edit").unwrap();
        assert_eq!(identity(&alias).unwrap(), owned);
        let journal = fs::read(p.journal()).unwrap();
        let mut options = opts(Some(CodexMode::Dedicated));
        options.force = true;
        assert!(
            wire_with_task_query(&p, true, options, &|_| panic!("unrequested backend")).is_err()
        );
        assert!(super::unwire(&p, true, false).is_err());
        assert_eq!(fs::read(p.journal()).unwrap(), journal);
        assert_eq!(fs::read(&alias).unwrap(), b"user edit");
        super::unwire(&p, true, true).unwrap();
        assert!(!alias.exists());
    }

    // Public synthetic account records deliberately contain an invalid secret:
    // wire must resolve aliases without decrypting or leasing the account store.
    fn r11_account(p: &CutoverPaths, label: &str, claude: bool) -> String {
        let identity = if claude {
            qb_core::accounts::Identity::Claude {
                account_uuid: format!("synthetic-{label}"),
                organization_uuid: None,
                email: format!("{label}@example.invalid"),
            }
        } else {
            qb_core::accounts::Identity::Codex {
                account_id: format!("synthetic-{label}"),
                email: format!("{label}@example.invalid"),
                user_id: None,
            }
        };
        let id = identity.id();
        fs::create_dir_all(p.qb_home.join("accounts")).unwrap();
        fs::write(p.qb_home.join("accounts").join(format!("{id}.json")),
            serde_json::to_vec(&serde_json::json!({
                "schema":1, "id":id, "provider":identity.provider(), "label":label,
                "email":format!("{label}@example.invalid"), "plan":null, "identity":identity,
                "source":{"kind":"oauth"}, "user_state":"paused", "health":{"kind":"ready"},
                "generation":1, "token_meta":{"expires_at":null,"last_refresh_at":null,"refresh_uncertain":false},
                "secret_dpapi_b64":"synthetic-not-a-credential"
            })).unwrap()).unwrap();
        id
    }

    fn r11_config(p: &CutoverPaths, mappings: &[(&str, &str)]) {
        let text = mappings
            .iter()
            .map(|(id, short)| format!("[accounts.'{id}']\nshort = '{short}'\n"))
            .collect::<String>();
        fs::write(p.qb_home.join("config.toml"), text).unwrap();
    }

    fn r111_shared_files(
        p: &CutoverPaths,
    ) -> Vec<(PathBuf, Vec<u8>, Identity, std::time::SystemTime)> {
        manifest(p)
            .entries
            .into_iter()
            .filter(|e| e.kind == Kind::Hardlink)
            .flat_map(|e| [e.path, e.target.unwrap()])
            .map(|path| {
                let bytes = fs::read(&path).unwrap();
                let id = identity(&path).unwrap();
                let modified = fs::metadata(&path).unwrap().modified().unwrap();
                (path, bytes, id, modified)
            })
            .collect()
    }

    #[test]
    fn r111_alias_upgrade_preserves_in_place_shared_agents_and_hooks_edits() {
        for name in ["AGENTS.md", "hooks.json"] {
            let (_dir, p) = fixture();
            run(&p, true, Some(CodexMode::Dedicated)).unwrap();
            let source = p.codex_config.parent().unwrap().join(name);
            let original_id = identity(&source).unwrap();
            let edited = if name == "AGENTS.md" {
                b"synthetic instructions edited after installation\n".as_slice()
            } else {
                b"{\"synthetic_local_edit\":true}\n".as_slice()
            };
            fs::write(&source, edited).unwrap();
            assert_eq!(identity(&source).unwrap(), original_id);
            let id = r11_account(&p, "shared-edit", false);
            r11_config(&p, &[(&id, "rh")]);
            let alias = p.npm_dir.join("codex-rh.cmd");
            let sources = snapshot(&p);
            let shared = r111_shared_files(&p);
            let owned = r32_owned(&p);
            let shared_records = |m: Manifest| {
                m.entries
                    .iter()
                    .filter(|e| e.kind == Kind::Hardlink)
                    .map(|e| serde_json::to_value(e).unwrap())
                    .collect::<Vec<_>>()
            };
            let records = shared_records(manifest(&p));
            let journal = fs::read(p.journal()).unwrap();

            let preview = run(&p, false, Some(CodexMode::Dedicated)).unwrap();
            assert_eq!(preview.changed, vec![alias.display().to_string()]);
            assert!(!alias.exists());
            assert_eq!(fs::read(p.journal()).unwrap(), journal);
            assert_eq!(snapshot(&p), sources);
            assert_eq!(r111_shared_files(&p), shared);
            assert_eq!(r32_owned(&p), owned);

            let applied = run(&p, true, Some(CodexMode::Dedicated)).unwrap();
            assert_eq!(applied.changed, vec![alias.display().to_string()]);
            let expected = format!(
                concat!(
                    "@echo off\r\nsetlocal DisableDelayedExpansion\r\n",
                    "rem quota-baton account preference alias\r\n",
                    "\"%~dp0codex-qb.cmd\" --account \"{}\" %*\r\n",
                ),
                id
            );
            assert_eq!(fs::read(&alias).unwrap(), expected.as_bytes());
            let m = manifest(&p);
            assert_eq!(m.account_aliases.len(), 1);
            assert_eq!(m.account_aliases[0].short, "rh");
            assert_eq!(m.account_aliases[0].account_id, id);
            assert_eq!(m.install_completed, Some(true));
            // Content-hash tolerance must not refresh shared ownership records.
            assert_eq!(shared_records(m), records);
            assert_eq!(snapshot(&p), sources);
            assert_eq!(r111_shared_files(&p), shared);
            assert_eq!(fs::read(&source).unwrap(), edited);
            let journal = fs::read(p.journal()).unwrap();
            let owned = r32_owned(&p);
            for apply in [false, true] {
                assert!(
                    run(&p, apply, Some(CodexMode::Dedicated))
                        .unwrap()
                        .changed
                        .is_empty()
                );
                assert_eq!(fs::read(p.journal()).unwrap(), journal);
                assert_eq!(snapshot(&p), sources);
                assert_eq!(r111_shared_files(&p), shared);
                assert_eq!(r32_owned(&p), owned);
                assert_eq!(fs::read(&alias).unwrap(), expected.as_bytes());
            }
        }
    }

    #[test]
    fn r111_alias_upgrade_rejects_same_byte_shared_hardlink_substitutes_even_force() {
        for name in ["AGENTS.md", "hooks.json"] {
            for replace_source in [false, true] {
                let (dir, p) = fixture();
                run(&p, true, Some(CodexMode::Dedicated)).unwrap();
                let source = p.codex_config.parent().unwrap().join(name);
                let q_link = p.codex_qb_home.join(name);
                let original_id = identity(&source).unwrap();
                assert_eq!(identity(&q_link).unwrap(), original_id);
                let replaced = if replace_source { &source } else { &q_link };
                let bytes = fs::read(replaced).unwrap();
                // Keep the old object alive; install a genuine foreign hardlink
                // with identical bytes, not merely an edited owned object.
                let held = dir.path().join("held-original-shared");
                fs::rename(replaced, &held).unwrap();
                let foreign = dir.path().join("foreign-shared");
                fs::write(&foreign, &bytes).unwrap();
                fs::hard_link(&foreign, replaced).unwrap();
                assert_ne!(identity(replaced).unwrap(), original_id);
                assert_eq!(identity(replaced).unwrap(), identity(&foreign).unwrap());
                assert_eq!(fs::read(replaced).unwrap(), bytes);
                let id = r11_account(&p, "shared-substitute", false);
                r11_config(&p, &[(&id, "rh")]);
                let alias = p.npm_dir.join("codex-rh.cmd");
                let journal = fs::read(p.journal()).unwrap();
                let sources = snapshot(&p);
                let shared = r111_shared_files(&p);
                let owned = r32_owned(&p);
                let held_id = identity(&held).unwrap();
                let foreign_id = identity(&foreign).unwrap();

                for force in [false, true] {
                    for apply in [false, true] {
                        let mut options = opts(Some(CodexMode::Dedicated));
                        options.force = force;
                        assert!(
                            wire_with_task_query(&p, apply, options, &|_| {
                                panic!("unrequested task backend")
                            })
                            .is_err(),
                            "{name}, replace_source={replace_source}, apply={apply}, force={force}"
                        );
                        assert!(!alias.exists());
                        assert!(!alias.with_extension("qb-pending").exists());
                        assert_eq!(fs::read(p.journal()).unwrap(), journal);
                        assert_eq!(snapshot(&p), sources);
                        assert_eq!(r111_shared_files(&p), shared);
                        assert_eq!(r32_owned(&p), owned);
                        assert_eq!(fs::read(&held).unwrap(), bytes);
                        assert_eq!(identity(&held).unwrap(), held_id);
                        assert_eq!(fs::read(&foreign).unwrap(), bytes);
                        assert_eq!(identity(&foreign).unwrap(), foreign_id);
                    }
                }
            }
        }
    }

    #[test]
    fn r111_interrupted_alias_addition_recovers_with_edited_shared_files() {
        for stage in ["after-create", "after-publish"] {
            let (_dir, p) = fixture();
            run(&p, true, Some(CodexMode::Dedicated)).unwrap();
            let source = p.codex_config.parent().unwrap();
            fs::write(source.join("AGENTS.md"), "synthetic edited instructions\n").unwrap();
            fs::write(source.join("hooks.json"), "{\"synthetic_edit\":true}\n").unwrap();
            let id = r11_account(&p, "shared-recovery", false);
            r11_config(&p, &[(&id, "rh")]);
            let alias = p.npm_dir.join("codex-rh.cmd");
            let sources = snapshot(&p);
            let shared = r111_shared_files(&p);
            let shared_records = |m: Manifest| {
                m.entries
                    .iter()
                    .filter(|e| e.kind == Kind::Hardlink)
                    .map(|e| serde_json::to_value(e).unwrap())
                    .collect::<Vec<_>>()
            };
            let records = shared_records(manifest(&p));
            INTERRUPT.with(|slot| *slot.borrow_mut() = Some((alias.clone(), stage)));
            assert!(run(&p, true, Some(CodexMode::Dedicated)).is_err());
            let pending = manifest(&p);
            assert!(pending.alias_install_pending, "{stage}");
            assert_eq!(pending.install_completed, Some(false));
            assert_eq!(shared_records(pending), records);
            assert_eq!(snapshot(&p), sources);
            assert_eq!(r111_shared_files(&p), shared);

            let journal = fs::read(p.journal()).unwrap();
            let preview = run(&p, false, Some(CodexMode::Dedicated)).unwrap();
            assert_eq!(preview.changed, vec![alias.display().to_string()]);
            assert_eq!(fs::read(p.journal()).unwrap(), journal);
            assert_eq!(snapshot(&p), sources);
            assert_eq!(r111_shared_files(&p), shared);
            run(&p, true, Some(CodexMode::Dedicated)).unwrap();
            let complete = manifest(&p);
            assert!(!complete.alias_install_pending);
            assert_eq!(complete.install_completed, Some(true));
            assert!(complete.entries.iter().all(|e| e.done));
            assert_eq!(complete.account_aliases.len(), 1);
            assert_eq!(complete.account_aliases[0].short, "rh");
            assert_eq!(complete.account_aliases[0].account_id, id);
            assert_eq!(shared_records(complete), records);
            let expected = format!(
                concat!(
                    "@echo off\r\nsetlocal DisableDelayedExpansion\r\n",
                    "rem quota-baton account preference alias\r\n",
                    "\"%~dp0codex-qb.cmd\" --account \"{}\" %*\r\n",
                ),
                id
            );
            assert_eq!(fs::read(&alias).unwrap(), expected.as_bytes());
            let journal = fs::read(p.journal()).unwrap();
            for apply in [false, true] {
                assert!(
                    run(&p, apply, Some(CodexMode::Dedicated))
                        .unwrap()
                        .changed
                        .is_empty()
                );
                assert_eq!(fs::read(p.journal()).unwrap(), journal);
                assert_eq!(snapshot(&p), sources);
                assert_eq!(r111_shared_files(&p), shared);
                assert_eq!(fs::read(&alias).unwrap(), expected.as_bytes());
            }
        }
    }

    #[test]
    fn r111_legacy_qi_extension_preserves_edited_shared_files_and_owned_records() {
        let (_dir, p) = fixture();
        run(&p, true, Some(CodexMode::Dedicated)).unwrap();
        r12_remove_image_home(&p);
        let source = p.codex_config.parent().unwrap();
        fs::write(
            source.join("AGENTS.md"),
            "synthetic legacy instructions edited\n",
        )
        .unwrap();
        fs::write(
            source.join("hooks.json"),
            "{\"synthetic_legacy_edit\":true}\n",
        )
        .unwrap();
        let sources = snapshot(&p);
        let shared = r111_shared_files(&p);
        let old = manifest(&p);
        assert_eq!(old.install_completed, Some(true));
        assert!(old.image_home.is_none());
        let records: Vec<_> = old
            .entries
            .iter()
            .filter(|e| e.kind == Kind::Hardlink)
            .map(|e| (e.path.clone(), serde_json::to_value(e).unwrap()))
            .collect();
        let qi = image_home::path(&p.codex_qb_home).unwrap();
        let journal = fs::read(p.journal()).unwrap();
        let owned = r32_owned(&p);
        assert!(
            !run(&p, false, Some(CodexMode::Dedicated))
                .unwrap()
                .changed
                .is_empty()
        );
        assert!(!qi.exists());
        assert_eq!(fs::read(p.journal()).unwrap(), journal);
        assert_eq!(snapshot(&p), sources);
        assert_eq!(r111_shared_files(&p), shared);
        assert_eq!(r32_owned(&p), owned);
        run(&p, true, Some(CodexMode::Dedicated)).unwrap();
        let complete = manifest(&p);
        assert_eq!(complete.image_home.as_ref(), Some(&qi));
        assert!(!complete.image_install_pending);
        assert_eq!(complete.install_completed, Some(true));
        assert!(complete.entries.iter().all(|e| e.done));
        for (path, record) in records {
            let entry = complete.entries.iter().find(|e| e.path == path).unwrap();
            assert_eq!(serde_json::to_value(entry).unwrap(), record);
        }
        for (path, bytes, id, modified) in shared {
            assert_eq!(fs::read(&path).unwrap(), bytes);
            assert_eq!(identity(&path).unwrap(), id);
            assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
        }
        for name in ["AGENTS.md", "hooks.json"] {
            assert_eq!(
                identity(&qi.join(name)).unwrap(),
                identity(&source.join(name)).unwrap()
            );
            assert_eq!(
                fs::read(qi.join(name)).unwrap(),
                fs::read(source.join(name)).unwrap()
            );
        }
        image_home::validate_config(&complete, &fs::read(qi.join("config.toml")).unwrap()).unwrap();
        assert_eq!(snapshot(&p), sources);
        let shared = r111_shared_files(&p);
        let journal = fs::read(p.journal()).unwrap();
        for apply in [false, true] {
            assert!(
                run(&p, apply, Some(CodexMode::Dedicated))
                    .unwrap()
                    .changed
                    .is_empty()
            );
            assert_eq!(fs::read(p.journal()).unwrap(), journal);
            assert_eq!(snapshot(&p), sources);
            assert_eq!(r111_shared_files(&p), shared);
        }
    }

    #[test]
    fn r11_fresh_dry_run_wire_idempotence_and_unwire_use_stable_metadata() {
        let (_dir, p) = fixture();
        let id = r11_account(&p, "friendly-label", false);
        r11_config(&p, &[(&id, "rh")]);
        let alias = p.npm_dir.join("codex-rh.cmd");
        let before = snapshot(&p);
        assert!(
            run(&p, false, Some(CodexMode::Dedicated))
                .unwrap()
                .changed
                .iter()
                .any(|p| p.ends_with("codex-rh.cmd"))
        );
        assert!(!alias.exists());
        assert!(!p.journal().exists());
        run(&p, true, Some(CodexMode::Dedicated)).unwrap();
        let m = manifest(&p);
        assert_eq!(m.account_aliases[0].account_id, id);
        assert_eq!(
            fs::read(&alias).unwrap(),
            account_alias::launcher_bytes(&m.account_aliases[0]).unwrap()
        );
        assert_eq!(snapshot(&p), before);
        let journal = fs::read(p.journal()).unwrap();
        assert!(
            run(&p, true, Some(CodexMode::Dedicated))
                .unwrap()
                .changed
                .is_empty()
        );
        assert_eq!(fs::read(p.journal()).unwrap(), journal);
        // Unwire must not load current account config or require account records.
        fs::write(p.qb_home.join("config.toml"), "invalid = [").unwrap();
        super::unwire(&p, true, false).unwrap();
        assert!(!alias.exists());
        assert_eq!(snapshot(&p), before);
    }

    #[test]
    fn r11_invalid_targets_and_late_alias_conflicts_leave_everything_unchanged() {
        for case in ["missing", "label", "claude", "existing", "pending"] {
            let (_dir, p) = fixture();
            let id = r11_account(&p, "friendly", case == "claude");
            let target = match case {
                "missing" => "cx-000000",
                "label" => "friendly",
                _ => &id,
            };
            r11_config(&p, &[(target, "rh")]);
            let conflict = p.npm_dir.join(if case == "pending" {
                "codex-rh.qb-pending"
            } else {
                "codex-rh.cmd"
            });
            if matches!(case, "existing" | "pending") {
                fs::write(&conflict, "foreign").unwrap();
            }
            let before = snapshot(&p);
            for apply in [false, true] {
                assert!(
                    run(&p, apply, Some(CodexMode::Dedicated)).is_err(),
                    "{case}"
                );
                assert!(!p.journal().exists());
                assert!(!p.codex_qb_home.exists());
                assert_eq!(snapshot(&p), before);
                if matches!(case, "existing" | "pending") {
                    assert_eq!(fs::read(&conflict).unwrap(), b"foreign");
                }
            }
        }
    }

    #[test]
    fn r11_addition_conflict_precedes_qi_upgrade_and_preserves_user_edits() {
        let (_dir, p) = fixture();
        run(&p, true, Some(CodexMode::Dedicated)).unwrap();
        r12_remove_image_home(&p);
        let q = p.codex_qb_home.join("config.toml");
        let text = format!(
            "r11_user_setting = 'keep'\n{}",
            fs::read_to_string(&q).unwrap()
        );
        fs::write(&q, &text).unwrap();
        let id = r11_account(&p, "friendly", false);
        r11_config(&p, &[(&id, "rh")]);
        let alias = p.npm_dir.join("codex-rh.cmd");
        fs::write(&alias, "foreign").unwrap();
        let journal = fs::read(p.journal()).unwrap();
        for apply in [false, true] {
            assert!(run(&p, apply, Some(CodexMode::Dedicated)).is_err());
            assert_eq!(fs::read(p.journal()).unwrap(), journal);
            assert_eq!(fs::read_to_string(&q).unwrap(), text);
            assert!(!image_home::path(&p.codex_qb_home).unwrap().exists());
        }
        fs::remove_file(&alias).unwrap();
        run(&p, true, Some(CodexMode::Dedicated)).unwrap();
        assert_eq!(fs::read_to_string(&q).unwrap(), text);
        let m = manifest(&p);
        assert!(m.image_home.is_some());
        assert_eq!(m.account_aliases.len(), 1);
        assert_eq!(m.install_completed, Some(true));
        assert!(!m.alias_install_pending && !m.image_install_pending);
    }

    #[test]
    fn r11_alias_extension_recovers_each_boundary_without_optional_replay() {
        for legacy_qi in [false, true] {
            for stage in ["after-create", "after-publish"] {
                let (_dir, p) = fixture();
                run(&p, true, Some(CodexMode::Dedicated)).unwrap();
                if legacy_qi {
                    r12_remove_image_home(&p);
                }
                let id = r11_account(&p, "friendly", false);
                r11_config(&p, &[(&id, "rh")]);
                let mut m = manifest(&p);
                let initial = r12_fake_recorded_actions(&mut m);
                atomic_json(&p.journal(), &m).unwrap();
                let _reset = R12ResetOptionalMutations;
                OPTIONAL_MUTATIONS.with(|slot| *slot.borrow_mut() = Some(initial.clone()));
                let alias = p.npm_dir.join("codex-rh.cmd");
                INTERRUPT.with(|slot| *slot.borrow_mut() = Some((alias.clone(), stage)));
                assert!(run(&p, true, Some(CodexMode::Dedicated)).is_err());
                let pending = manifest(&p);
                assert!(pending.alias_install_pending);
                assert!(!pending.image_install_pending);
                let unproven = pending
                    .entries
                    .iter()
                    .find(|e| e.path == alias)
                    .unwrap()
                    .pending
                    .clone()
                    .unwrap();
                run(&p, true, Some(CodexMode::Dedicated)).unwrap();
                let complete = manifest(&p);
                assert!(!complete.alias_install_pending);
                assert_eq!(complete.install_completed, Some(true));
                assert!(complete.entries.iter().all(|e| e.done));
                if stage == "after-create" {
                    assert!(unproven.exists());
                }
                OPTIONAL_MUTATIONS.with(|slot| assert_eq!(slot.borrow().as_ref(), Some(&initial)));
            }
        }
    }

    #[test]
    fn r11_mapping_edits_and_replaced_alias_refuse_before_writes_even_force() {
        let (_dir, p) = fixture();
        let id = r11_account(&p, "one", false);
        r11_config(&p, &[(&id, "rh")]);
        run(&p, true, Some(CodexMode::Dedicated)).unwrap();
        let journal = fs::read(p.journal()).unwrap();
        let alias = p.npm_dir.join("codex-rh.cmd");
        for mapping in [vec![], vec![(&id[..], "aa")]] {
            r11_config(&p, &mapping);
            assert!(run(&p, true, Some(CodexMode::Dedicated)).is_err());
            assert_eq!(fs::read(p.journal()).unwrap(), journal);
        }
        r11_config(&p, &[(&id, "rh")]);
        let bytes = fs::read(&alias).unwrap();
        fs::rename(&alias, p.npm_dir.join("held-original.cmd")).unwrap();
        fs::write(&alias, &bytes).unwrap();
        for force in [false, true] {
            let mut options = opts(Some(CodexMode::Dedicated));
            options.force = force;
            assert!(
                wire_with_task_query(&p, true, options, &|_| panic!("unrequested backend"))
                    .is_err()
            );
            assert!(super::unwire(&p, true, force).is_err());
            assert_eq!(fs::read(p.journal()).unwrap(), journal);
            assert_eq!(fs::read(&alias).unwrap(), bytes);
        }
    }

    const KEY: &str = "synthetic-client-KEY-9281";
    const SECRET: &str = "synthetic-nested-SECRET-7126";
    fn fixture() -> (tempfile::TempDir, CutoverPaths) {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.sandbox/r3-cutover-tests");
        fs::create_dir_all(&root).unwrap();
        let root = fs::canonicalize(root).unwrap();
        let dir = qb_testkit::fixture::tempdir_in(root).unwrap();
        let source = dir.path().join(".codex");
        let npm = dir.path().join("App Data/npm");
        crate::fixture_support::private_directory(&source).unwrap();
        crate::fixture_support::private_directory(&npm).unwrap();
        fs::write(npm.join("codex.cmd"), "synthetic").unwrap();
        fs::write(npm.join("claude.cmd"), "synthetic-never-executed").unwrap();
        fs::write(
            source.join("config.toml"),
            format!(
                r#"# synthetic direct source
model = "synthetic-model"
model_provider = "cliproxyapi"
model_catalog_json = "catalog.json"
experimental_realtime_ws_base_url = "ws://127.0.0.1:10100/ws"
experimental_realtime_webrtc_call_base_url = "http://localhost:10100/realtime"
unrelated = "preserve-me"
[model_providers.cliproxyapi]
base_url = "http://127.0.0.1:10100/v1"
experimental_bearer_token = "{SECRET}"
[model_providers.unused]
base_url = "https://example.invalid/v1"
[mcp_servers.synthetic.env]
ARBITRARY_CREDENTIAL = "{SECRET}"
[hooks.state.'C:\synthetic\hooks.json:session_start:0:0']
trusted_hash = "synthetic-hook-hash"
"#
            ),
        )
        .unwrap();
        fs::write(
            source.join("auth.json"),
            format!(r#"{{"auth_mode":"chatgpt","tokens":{{"access_token":"{SECRET}"}}}}"#),
        )
        .unwrap();
        for name in SHARED {
            fs::create_dir(source.join(name)).unwrap();
            fs::write(source.join(name).join("source-marker"), name).unwrap();
        }
        fs::write(source.join("AGENTS.md"), "synthetic instructions").unwrap();
        fs::write(source.join("hooks.json"), "{}").unwrap();
        let claude_settings = dir.path().join("claude/settings.json");
        crate::fixture_support::private_directory(claude_settings.parent().unwrap()).unwrap();
        fs::write(&claude_settings, format!(r#"{{"env":{{"ANTHROPIC_AUTH_TOKEN":"{SECRET}"}},"nested":{{"innocent":"{SECRET}"}}}}"#)).unwrap();
        let qb_home = dir.path().join("quota-baton");
        crate::fixture_support::private_directory(&qb_home).unwrap();
        let client_key = qb_home.join("client.key");
        fs::write(&client_key, KEY).unwrap();
        let p = CutoverPaths {
            qb_home,
            codex_auth: source.join("auth.json"),
            codex_config: source.join("config.toml"),
            codex_qb_home: dir.path().join(".codex-acct/qb"),
            local_app_data: Some(dir.path().join("AppData/Local")),
            npm_dir: npm.clone(),
            codex_session_auth: Vec::new(),
            codex_session_homes: Vec::new(),
            session_homes_file: None,
            session_homes_warning: None,
            codex_realtime_items: Vec::new(),
            claude_command: Some(npm.join("claude.cmd")),
            claude_settings,
            client_key,
            report_roots: Vec::new(),
            scan_roots: Vec::new(),
        };
        (dir, p)
    }
    fn opts(mode: Option<CodexMode>) -> WireOptions {
        WireOptions {
            codex_mode: mode,
            claude_mode: Some(ClaudeMode::Default),
            ..WireOptions::default()
        }
    }
    fn run(p: &CutoverPaths, apply: bool, mode: Option<CodexMode>) -> Result<Report> {
        wire_with_task_query(p, apply, opts(mode), &|_| {
            panic!("unrequested task backend")
        })
    }
    fn output(r: &Report) -> String {
        r.summary
            .iter()
            .chain(&r.changed)
            .chain(&r.warnings)
            .chain(&r.diff)
            .chain(&r.report_only)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    }
    fn manifest(p: &CutoverPaths) -> Manifest {
        serde_json::from_slice(&fs::read(p.journal()).unwrap()).unwrap()
    }
    fn snapshot(p: &CutoverPaths) -> Vec<Vec<u8>> {
        let source = p.codex_config.parent().unwrap();
        ["config.toml", "auth.json", "AGENTS.md", "hooks.json"]
            .iter()
            .map(|n| source.join(n))
            .chain(SHARED.iter().map(|n| source.join(n).join("source-marker")))
            .map(|path| fs::read(path).unwrap())
            .collect()
    }

    #[test]
    fn detection_uses_auth_effective_endpoint_and_explicit_overrides() {
        let (_dir, p) = fixture();
        assert_eq!(
            resolve_codex_mode(&p, &opts(None)).unwrap(),
            CodexMode::Dedicated
        );
        fs::write(&p.codex_auth, r#"{"auth_mode":"apikey"}"#).unwrap();
        assert_eq!(
            resolve_codex_mode(&p, &opts(None)).unwrap(),
            CodexMode::Default
        );
        for url in [
            "http://127.0.0.1:101000/v1",
            "https://127.0.0.1:10100.evil.invalid",
            "http://127.0.0.1:10100@evil.invalid",
            "https://example.invalid/v1",
        ] {
            fs::write(&p.codex_config, format!("openai_base_url = '{url}'\n[model_providers.unused]\nbase_url = 'http://127.0.0.1:10100/v1'\n")).unwrap();
            assert_eq!(
                resolve_codex_mode(&p, &opts(None)).unwrap(),
                CodexMode::Dedicated
            );
        }
        fs::write(
            &p.codex_config,
            "model_provider = 'openai'\nopenai_base_url = 'http://[::1]:10100/v1'\n",
        )
        .unwrap();
        assert_eq!(
            resolve_codex_mode(&p, &opts(None)).unwrap(),
            CodexMode::Default
        );
        fs::write(&p.codex_config, "model_provider = 'other'\nopenai_base_url = 'http://127.0.0.1:10100/v1'\n[model_providers.other]\nbase_url = 'https://example.invalid'\n").unwrap();
        assert_eq!(
            resolve_codex_mode(&p, &opts(None)).unwrap(),
            CodexMode::Dedicated
        );
        for (name, mode) in [
            ("default", CodexMode::Default),
            ("dedicated", CodexMode::Dedicated),
            ("none", CodexMode::None),
        ] {
            assert_eq!(name.parse::<CodexMode>().unwrap(), mode);
            assert_eq!(resolve_codex_mode(&p, &opts(Some(mode))).unwrap(), mode);
        }
        fs::remove_file(&p.codex_auth).unwrap();
        assert_eq!(
            resolve_codex_mode(&p, &opts(None)).unwrap(),
            CodexMode::Dedicated
        );
    }
    #[test]
    fn malformed_input_errors_have_no_secret_or_parser_source_chain() {
        let (_dir, p) = fixture();
        fs::write(&p.codex_config, format!("secret = '{SECRET}\n")).unwrap();
        for error in [
            resolve_codex_mode(&p, &opts(None)).unwrap_err(),
            run(&p, false, Some(CodexMode::Dedicated)).unwrap_err(),
        ] {
            let text = format!("{error:#}\n{error:?}");
            assert!(!text.contains(SECRET));
            assert!(!text.contains("secret ="));
        }
        fs::write(
            &p.codex_config,
            "openai_base_url = 'http://localhost:10100/v1'\n",
        )
        .unwrap();
        fs::write(&p.codex_auth, format!("{{\"secret\":\"{SECRET}")).unwrap();
        let error = resolve_codex_mode(&p, &opts(None)).unwrap_err();
        assert!(!format!("{error:#}\n{error:?}").contains(SECRET));
    }
    #[test]
    fn preview_writes_nothing_and_redacts_every_report_stream() {
        let (_dir, p) = fixture();
        let before = snapshot(&p);
        fs::remove_file(&p.client_key).unwrap();
        let text = output(&run(&p, false, None).unwrap());
        assert!(!text.contains(SECRET));
        assert!(!text.contains(KEY));
        assert!(text.contains("<client key>"));
        assert!(text.contains("@@ "));
        assert!(text.contains(USAGE));
        assert!(text.contains(HERDR));
        assert!(!p.codex_qb_home.exists());
        assert!(!p.journal().exists());
        assert!(!p.npm_dir.join("codex-qb.cmd").exists());
        assert_eq!(before, snapshot(&p));
    }
    #[test]
    fn transform_preserves_unrelated_keys_copies_trust_and_places_endpoint_before_tables() {
        let (_dir, p) = fixture();
        let text = String::from_utf8(config_bytes(&p, 10277).unwrap()).unwrap();
        let doc = text.parse::<DocumentMut>().unwrap();
        assert_eq!(
            doc["openai_base_url"].as_str(),
            Some("http://127.0.0.1:10277/v1")
        );
        assert!(text.find("openai_base_url").unwrap() < text.find('[').unwrap());
        for key in [
            "model_provider",
            "model_catalog_json",
            "experimental_realtime_ws_base_url",
            "experimental_realtime_webrtc_call_base_url",
        ] {
            assert!(doc.get(key).is_none());
        }
        assert!(doc["model_providers"].get("cliproxyapi").is_none());
        assert_eq!(
            doc["model_providers"]["unused"]["base_url"].as_str(),
            Some("https://example.invalid/v1")
        );
        assert_eq!(doc["unrelated"].as_str(), Some("preserve-me"));
        let key = format!(
            "{}:session_start:0:0",
            p.codex_qb_home.join("hooks.json").display()
        );
        assert_eq!(
            doc["hooks"]["state"][key.as_str()]["trusted_hash"].as_str(),
            Some("synthetic-hook-hash")
        );
        let launcher = String::from_utf8(launcher().unwrap()).unwrap();
        assert!(launcher.starts_with("@echo off\r\nsetlocal DisableDelayedExpansion\r\nrem "));
        assert!(launcher.contains("set \"CODEX_HOME=%USERPROFILE%\\.codex-acct\\qb\"\r\n"));
        assert!(launcher.contains(
            "launch-client --client codex --command \"%APPDATA%\\npm\\codex.cmd\" -- %*\r\n"
        ));
        assert!(launcher.ends_with("chcp %QB_CODEPAGE% >nul\r\nendlocal & exit /b %QB_EXIT%\r\n"));
        assert!(normal_path(&p.codex_qb_home).contains(".codex-acct"));
    }
    #[test]
    fn none_without_codex_inputs_and_no_detach_or_task_side_effects() {
        let (_dir, mut p) = fixture();
        p.codex_config = p.qb_home.join("missing/config.toml");
        p.codex_auth = p.qb_home.join("missing/auth.json");
        p.npm_dir = p.qb_home.join("missing/npm");
        let original = fs::read(&p.claude_settings).unwrap();
        for apply in [false, true] {
            assert!(!output(&run(&p, apply, Some(CodexMode::None)).unwrap()).contains(KEY));
        }
        unwire(&p, true, false).unwrap();
        assert_eq!(original, fs::read(&p.claude_settings).unwrap());
        assert!(!p.codex_qb_home.exists());
        for mode in [CodexMode::None, CodexMode::Dedicated] {
            let options = WireOptions {
                detach_chatgpt_session_homes: true,
                ..opts(Some(mode))
            };
            assert!(wire_with_task_query(&p, false, options, &|_| panic!("task backend")).is_err());
        }
    }
    #[test]
    fn roundtrip_keeps_sources_and_sessions_and_retained_home_can_rewire() {
        let (_dir, p) = fixture();
        let before = snapshot(&p);
        let claude = fs::read(&p.claude_settings).unwrap();
        for pass in 0..2 {
            assert!(!output(&run(&p, true, None).unwrap()).contains(KEY));
            for name in SHARED {
                let link = p.codex_qb_home.join(name);
                assert!(reparse(&link).unwrap());
                assert!(target_same(
                    &fs::read_link(link).unwrap(),
                    &p.codex_config.parent().unwrap().join(name)
                ));
            }
            for name in ["AGENTS.md", "hooks.json"] {
                assert_eq!(
                    identity(&p.codex_qb_home.join(name)).unwrap(),
                    identity(&p.codex_config.parent().unwrap().join(name)).unwrap()
                );
            }
            let sessions = p.codex_qb_home.join("sessions");
            fs::create_dir_all(&sessions).unwrap();
            fs::write(
                sessions.join(format!("synthetic-{pass}.jsonl")),
                "synthetic session",
            )
            .unwrap();
            unwire(&p, true, false).unwrap();
            assert!(sessions.join("synthetic-0.jsonl").exists());
            assert!(manifest(&p).retained);
            assert!(!p.codex_qb_home.join("auth.json").exists());
            assert!(!p.npm_dir.join("codex-qb.cmd").exists());
            assert_eq!(before, snapshot(&p));
            assert_eq!(claude, fs::read(&p.claude_settings).unwrap());
        }
    }
    #[test]
    fn changed_file_refuses_per_file_force_removes_only_owned_identity() {
        let (_dir, p) = fixture();
        let before = snapshot(&p);
        run(&p, true, None).unwrap();
        let launcher = p.npm_dir.join("codex-qb.cmd");
        fs::write(&launcher, "edited launcher").unwrap();
        assert!(
            unwire(&p, true, false)
                .unwrap_err()
                .to_string()
                .contains("codex-qb.cmd")
        );
        assert!(launcher.exists());
        assert!(p.journal().exists());
        assert!(!p.codex_qb_home.join("auth.json").exists());
        unwire(&p, true, true).unwrap();
        assert!(!launcher.exists());
        assert!(!p.journal().exists());
        assert_eq!(before, snapshot(&p));
    }
    #[test]
    fn replacement_identity_and_retargeted_junction_survive_force() {
        let (_dir, p) = fixture();
        run(&p, true, None).unwrap();
        let launcher = p.npm_dir.join("codex-qb.cmd");
        fs::rename(&launcher, p.npm_dir.join("old-launcher")).unwrap();
        fs::write(&launcher, "unowned replacement").unwrap();
        let link = p.codex_qb_home.join("skills");
        fs::remove_dir(&link).unwrap();
        fs::create_dir(&link).unwrap();
        junction(&link, &p.npm_dir).unwrap();
        assert!(unwire(&p, true, true).is_err());
        assert_eq!(fs::read_to_string(launcher).unwrap(), "unowned replacement");
        assert!(reparse(&link).unwrap());
        assert!(p.npm_dir.join("codex.cmd").exists());
        fs::remove_dir(link).unwrap();
    }
    #[test]
    fn missing_launcher_and_unowned_collisions_are_refused_before_journal() {
        let (_dir, p) = fixture();
        fs::remove_file(p.npm_dir.join("codex.cmd")).unwrap();
        assert!(run(&p, false, None).is_err());
        assert!(!p.journal().exists());
        fs::write(p.npm_dir.join("codex.cmd"), "synthetic").unwrap();
        fs::write(p.npm_dir.join("codex-qb.cmd"), "unowned").unwrap();
        assert!(run(&p, true, None).is_err());
        assert!(!p.journal().exists());
        fs::remove_file(p.npm_dir.join("codex-qb.cmd")).unwrap();
        fs::create_dir_all(&p.codex_qb_home).unwrap();
        assert!(run(&p, false, None).is_err());
        fs::remove_dir(&p.codex_qb_home).unwrap();
        for name in ["AGENTS.md", "hooks.json"] {
            fs::remove_file(p.codex_config.parent().unwrap().join(name)).unwrap();
        }
        run(&p, true, None).unwrap();
        assert!(!p.codex_qb_home.join("hooks.json").exists());
        unwire(&p, true, false).unwrap();
    }
    #[test]
    fn invalid_task_scope_is_rejected_before_any_mutation() {
        for mode in [CodexMode::Dedicated, CodexMode::None] {
            for invalid in 0..3 {
                let (_dir, p) = fixture();
                run(&p, true, Some(mode)).unwrap();
                let mut m = manifest(&p);
                m.tasks = vec![TaskJournal {
                    name: if invalid == 0 {
                        "unrelated-synthetic-task"
                    } else {
                        "cliproxyapi-proxy"
                    }
                    .into(),
                    was_enabled: true,
                    after_enabled: invalid == 2,
                }];
                if invalid == 1 {
                    m.tasks.push(m.tasks[0].clone());
                }
                atomic_json(&p.journal(), &m).unwrap();
                let before = resume_snapshot(&p);
                let sources = snapshot(&p);
                for apply in [false, true] {
                    let error = run(&p, apply, Some(mode)).unwrap_err();
                    assert!(error.to_string().contains("CPA 예약 작업 범위/상태"));
                    for force in [false, true] {
                        // Public dispatcher must validate schema 3 before touching any backend.
                        let error = super::super::unwire(&p, apply, force).unwrap_err();
                        assert!(error.to_string().contains("CPA 예약 작업 범위/상태"));
                        assert_eq!(resume_snapshot(&p), before);
                        assert_eq!(snapshot(&p), sources);
                    }
                }
            }
        }
    }

    #[test]
    fn creation_and_publication_interruptions_recover_without_adopting_unknown_scratch() {
        for target in ["parent", "home", "log", "agents", "auth.json"] {
            for stage in ["after-create", "after-publish"] {
                for resume in [false, true] {
                    let (_dir, p) = fixture();
                    let sources = snapshot(&p);
                    let path = match target {
                        "parent" => p.codex_qb_home.parent().unwrap().to_path_buf(),
                        "home" => p.codex_qb_home.clone(),
                        name => p.codex_qb_home.join(name),
                    };
                    INTERRUPT.with(|slot| *slot.borrow_mut() = Some((path.clone(), stage)));
                    assert!(
                        run(&p, true, None)
                            .unwrap_err()
                            .to_string()
                            .contains("synthetic creation interruption")
                    );
                    let m = manifest(&p);
                    let e = m.entries.iter().find(|e| e.path == path).unwrap();
                    assert!(!e.done);
                    assert!(e.identity.is_none());
                    let scratch = pending_path(e);
                    let mut unproven = None;
                    if stage == "after-create" {
                        assert!(!exists(&path).unwrap());
                        assert!(e.pending_identity.is_none());
                        let marker = if e.kind == Kind::File {
                            scratch.clone()
                        } else {
                            fs::create_dir(scratch.join("sessions")).unwrap();
                            scratch.join("sessions/unowned.jsonl")
                        };
                        fs::write(&marker, "unowned scratch content").unwrap();
                        unproven = Some((identity(&scratch).unwrap(), marker));
                    } else {
                        assert!(e.pending_identity.is_some());
                        assert!(matches_entry(e, false).unwrap());
                    }
                    let report = if resume {
                        let report = run(&p, true, None).unwrap();
                        assert!(manifest(&p).entries.iter().all(|e| e.done));
                        report
                    } else {
                        super::super::unwire(&p, true, true).unwrap()
                    };
                    if let Some((id, marker)) = &unproven {
                        assert_eq!(identity(&scratch).unwrap(), *id);
                        assert_eq!(
                            fs::read_to_string(marker).unwrap(),
                            "unowned scratch content"
                        );
                        assert!(output(&report).contains(scratch.to_str().unwrap()));
                    }
                    if resume {
                        let sessions = p.codex_qb_home.join("sessions");
                        fs::create_dir(&sessions).unwrap();
                        fs::write(sessions.join("kept.jsonl"), "resumable history").unwrap();
                        super::super::unwire(&p, true, true).unwrap();
                        assert_eq!(
                            fs::read_to_string(sessions.join("kept.jsonl")).unwrap(),
                            "resumable history"
                        );
                    }
                    if let Some((id, marker)) = unproven {
                        assert_eq!(identity(&scratch).unwrap(), id);
                        assert_eq!(
                            fs::read_to_string(marker).unwrap(),
                            "unowned scratch content"
                        );
                    }
                    assert_eq!(snapshot(&p), sources);
                }
            }
        }
    }

    #[test]
    fn scratch_scope_rejects_unknown_and_session_paths_without_mutation() {
        for abandoned in [false, true] {
            for invalid in [
                "sessions",
                "../escape",
                ".qb-scratch-config.toml-1-2-3:stream",
                ".qb-scratch-auth.json-1-2-3",
            ] {
                let (_dir, p) = fixture();
                run(&p, true, None).unwrap();
                let mut m = manifest(&p);
                let e = m
                    .entries
                    .iter_mut()
                    .find(|e| e.path == p.codex_qb_home.join("config.toml"))
                    .unwrap();
                let bad = p.codex_qb_home.join(invalid);
                if abandoned {
                    e.abandoned.push(bad);
                } else {
                    e.pending = Some(bad);
                }
                atomic_json(&p.journal(), &m).unwrap();
                let before = resume_snapshot(&p);
                assert!(run(&p, true, None).is_err());
                assert!(super::super::unwire(&p, true, true).is_err());
                assert_eq!(resume_snapshot(&p), before);
            }
        }
    }

    #[test]
    fn publication_refuses_existing_final_objects_without_clobbering() {
        for name in ["log", "agents", "auth.json"] {
            let (_dir, p) = fixture();
            let path = p.codex_qb_home.join(name);
            INTERRUPT.with(|slot| *slot.borrow_mut() = Some((path.clone(), "after-create")));
            assert!(run(&p, true, None).is_err());
            let mut m = manifest(&p);
            let i = m.entries.iter().position(|e| e.path == path).unwrap();
            let scratch = pending_path(&m.entries[i]);
            // Synthetic state immediately after the durable identity write.
            m.entries[i].pending_identity = Some(identity(&scratch).unwrap());
            atomic_json(&p.journal(), &m).unwrap();
            let marker = if m.entries[i].kind == Kind::File {
                fs::write(&path, "unknown final file").unwrap();
                path.clone()
            } else {
                fs::create_dir(&path).unwrap();
                fs::create_dir(path.join("sessions")).unwrap();
                let marker = path.join("sessions/unknown.jsonl");
                fs::write(&marker, "unknown final directory").unwrap();
                marker
            };
            let id = identity(&path).unwrap();
            let content = fs::read(&marker).unwrap();
            if m.entries[i].kind != Kind::File {
                // Exercise the native no-replace primitive too, independently
                // of install_directory's earlier exists check.
                assert!(publish_directory(&scratch, &path).is_err());
            }
            let result = if m.entries[i].kind == Kind::File {
                install_file(&p, &mut m, i)
            } else {
                install_directory(&p, &mut m, i)
            };
            assert!(result.is_err());
            assert_eq!(identity(&path).unwrap(), id);
            assert_eq!(fs::read(&marker).unwrap(), content);
            assert!(run(&p, true, None).is_err());
            assert!(super::super::unwire(&p, true, true).is_err());
            assert_eq!(identity(&path).unwrap(), id);
            assert_eq!(fs::read(&marker).unwrap(), content);
        }
    }

    #[test]
    fn completed_entry_boundaries_resume_and_unwire_is_idempotent() {
        let (_dir, p) = fixture();
        run(&p, true, None).unwrap();
        let template = manifest(&p);
        unwire(&p, true, false).unwrap();
        for boundary in 0..=template.entries.len() {
            let mut m: Manifest =
                serde_json::from_slice(&serde_json::to_vec(&template).unwrap()).unwrap();
            for e in &mut m.entries {
                e.done = false;
                e.removed = false;
                if e.kind != Kind::Hardlink {
                    e.identity = None;
                }
                e.pending_identity = None;
            }
            // Keep the full ownership plan durable while publishing only a prefix.
            // R12 manifests must always include Qi's home/log/config entries.
            atomic_json(&p.journal(), &m).unwrap();
            install_entry_range(&p, &mut m, 0, boundary).unwrap();
            assert!(m.entries[..boundary].iter().all(|e| e.done));
            assert!(m.entries[boundary..].iter().all(|e| !e.done));
            atomic_json(&p.journal(), &m).unwrap();
            run(&p, true, None).unwrap();
            unwire(&p, true, false).unwrap();
            assert!(!p.journal().exists());
            assert!(!p.codex_qb_home.exists());
            // Once the journal is gone, the public dispatcher owns the no-op;
            // it cannot select this schema-specific helper without a journal.
            assert!(super::super::unwire(&p, true, false).is_ok());
        }
    }
    #[test]
    fn unrecorded_directory_identity_and_sessions_manifest_paths_are_refused() {
        let (_dir, p) = fixture();
        run(&p, true, None).unwrap();
        let mut m = manifest(&p);
        let root = m
            .entries
            .iter_mut()
            .find(|e| e.path == p.codex_qb_home)
            .unwrap();
        root.identity = None;
        root.pending_identity = None;
        root.done = false;
        atomic_json(&p.journal(), &m).unwrap();
        assert!(unwire(&p, true, true).is_err());
        assert!(p.codex_qb_home.exists());
        let mut m = manifest(&p);
        m.entries.push(
            new_entry(
                p.codex_qb_home.join("sessions"),
                Kind::Directory,
                None,
                None,
                true,
            )
            .unwrap(),
        );
        assert!(validate_manifest(&p, &m).is_err());
    }
    #[test]
    fn interrupted_pending_write_resumes_by_exact_identity_and_publishes_atomic_file() {
        let (_dir, p) = fixture();
        run(&p, true, None).unwrap();
        let mut m = manifest(&p);
        unwire(&p, true, false).unwrap();
        for e in &mut m.entries {
            e.done = false;
            e.removed = false;
            if e.kind != Kind::Hardlink {
                e.identity = None;
            }
            e.pending_identity = None;
        }
        let first_file = m.entries.iter().position(|e| e.kind == Kind::File).unwrap();
        atomic_json(&p.journal(), &m).unwrap();
        install_entry_range(&p, &mut m, 0, first_file).unwrap();
        assert!(m.entries[..first_file].iter().all(|e| e.done));
        assert!(m.entries[first_file..].iter().all(|e| !e.done));
        let tmp = pending_path(&m.entries[first_file]);
        fs::write(&tmp, "interrupted incomplete synthetic bytes").unwrap();
        m.entries[first_file].pending_identity = Some(identity(&tmp).unwrap());
        atomic_json(&p.journal(), &m).unwrap();
        run(&p, true, None).unwrap();
        assert!(!tmp.exists());
        assert_eq!(
            hash_file(&m.entries[first_file].path).unwrap(),
            m.entries[first_file].hash
        );
        unwire(&p, true, false).unwrap();
        assert!(!p.journal().exists());
    }
    #[test]
    fn junction_conversion_interruption_and_nonempty_log_are_safe() {
        let (_dir, p) = fixture();
        run(&p, true, None).unwrap();
        let mut m = manifest(&p);
        let entry = m
            .entries
            .iter_mut()
            .find(|e| e.kind == Kind::Junction)
            .unwrap();
        fs::remove_dir(&entry.path).unwrap();
        fs::create_dir(&entry.path).unwrap();
        entry.identity = Some(identity(&entry.path).unwrap());
        entry.done = false;
        atomic_json(&p.journal(), &m).unwrap();
        run(&p, true, None).unwrap();
        let log = p.codex_qb_home.join("log/runtime.log");
        fs::write(&log, "synthetic runtime data").unwrap();
        let report = unwire(&p, true, false).unwrap();
        assert_eq!(fs::read_to_string(&log).unwrap(), "synthetic runtime data");
        assert!(manifest(&p).retained);
        assert!(report.warnings.iter().any(|line| line.contains("log")));
    }
    #[test]
    fn unproven_matching_file_or_pending_is_preserved_even_with_force() {
        for force in [false, true] {
            for pending in [false, true] {
                let (_dir, p) = fixture();
                run(&p, true, None).unwrap();
                let mut m = manifest(&p);
                let e = m
                    .entries
                    .iter_mut()
                    .find(|e| e.path == p.npm_dir.join("codex-qb.cmd"))
                    .unwrap();
                let bytes = fs::read(&e.path).unwrap();
                // Keep the owned inode alive while creating a byte-identical substitute.
                fs::rename(&e.path, p.npm_dir.join("owned-launcher-kept")).unwrap();
                let substitute = if pending {
                    pending_path(e)
                } else {
                    e.path.clone()
                };
                fs::write(&substitute, &bytes).unwrap();
                e.identity = None;
                e.pending_identity = None;
                e.done = false;
                assert_eq!(hash_file(&substitute).unwrap(), e.hash);
                assert!(
                    !if pending {
                        pending_matches(e, force)
                    } else {
                        matches_entry(e, force)
                    }
                    .unwrap()
                );
                atomic_json(&p.journal(), &m).unwrap();
                let result = unwire(&p, true, force);
                if pending {
                    assert!(
                        output(&result.unwrap()).contains("identity가 기록되지 않은 임시 경로")
                    );
                } else {
                    assert!(result.is_err());
                    assert!(p.journal().exists());
                }
                assert_eq!(fs::read(&substitute).unwrap(), bytes);
            }
        }
    }
    #[test]
    fn published_file_recovers_from_pending_identity_before_final_identity_save() {
        let (_dir, p) = fixture();
        run(&p, true, None).unwrap();
        let mut m = manifest(&p);
        let path = p.npm_dir.join("codex-qb.cmd");
        let e = m.entries.iter_mut().find(|e| e.path == path).unwrap();
        assert_eq!(e.pending_identity.as_ref(), Some(&identity(&path).unwrap()));
        assert!(!pending_path(e).exists()); // publication completed; final state write did not
        e.identity = None;
        e.done = false;
        assert!(matches_entry(e, false).unwrap());
        atomic_json(&p.journal(), &m).unwrap();
        run(&p, true, None).unwrap();
        let recovered = manifest(&p);
        let e = recovered.entries.iter().find(|e| e.path == path).unwrap();
        assert!(e.done);
        assert_eq!(e.identity.as_ref(), Some(&identity(&path).unwrap()));
        unwire(&p, true, false).unwrap();
        assert!(!path.exists());
        assert!(!p.journal().exists());
    }
    #[test]
    fn forced_claude_restore_keeps_bom_crlf_order_spacing_and_user_edits_byte_for_byte() {
        let (_dir, p) = fixture();
        let original = concat!(
            "{\r\n\t\"z-first\" : [1, 2],\r\n",
            "\t\"env\" : { \"KEEP\" : \"untouched\", \"ANTHROPIC_BASE_URL\" : \"old-url\", ",
            "\"ANTHROPIC_AUTH_TOKEN\" : \"old-token\" },\r\n\t\"a-last\" : {\"edited\" : false}\r\n}\r\n"
        );
        let original_bytes = [b"\xef\xbb\xbf".as_slice(), original.as_bytes()].concat();
        fs::write(&p.claude_settings, &original_bytes).unwrap();
        run(&p, true, None).unwrap();
        let installed = fs::read(&p.claude_settings).unwrap();
        let edited = String::from_utf8(installed)
            .unwrap()
            .replace("\"edited\" : false", "\"edited\" : true");
        fs::write(&p.claude_settings, edited.as_bytes()).unwrap();
        assert!(unwire(&p, true, false).is_err());
        unwire(&p, true, true).unwrap();
        let expected = String::from_utf8(original_bytes)
            .unwrap()
            .replace("\"edited\" : false", "\"edited\" : true");
        assert_eq!(fs::read(&p.claude_settings).unwrap(), expected.as_bytes());
    }
    #[test]
    fn forced_env_removal_preserves_other_member_text_and_handles_absent_owned_keys() {
        for (current, expected) in [
            (
                r#"{ "env" : { "ANTHROPIC_BASE_URL" : "qb", "KEEP" : [1, 2] }, "last":true }"#,
                r#"{ "env" : {  "KEEP" : [1, 2] }, "last":true }"#,
            ),
            (
                r#"{ "env" : { "KEEP" : [1, 2], "ANTHROPIC_BASE_URL" : "qb" }, "last":true }"#,
                r#"{ "env" : { "KEEP" : [1, 2] }, "last":true }"#,
            ),
            (
                r#"{ "env" : { "ANTHROPIC_BASE_URL" : "qb" }, "last":true }"#,
                r#"{ "env" : {  }, "last":true }"#,
            ),
        ] {
            assert_eq!(
                restore_claude_env_text(br#"{"env":{"KEEP":[1,2]}}"#, current).unwrap(),
                expected
            );
        }
    }
    #[test]
    fn shared_directory_source_junction_keeps_logical_target_and_survives_unwire() {
        let (dir, p) = fixture();
        let source = p.codex_config.parent().unwrap().join("skills");
        let target = dir.path().join("fixture-shared-skills");
        fs::create_dir(&target).unwrap();
        let marker = target.join("source-marker");
        fs::write(&marker, "skills").unwrap();
        fs::remove_file(source.join("source-marker")).unwrap();
        fs::remove_dir(&source).unwrap();
        fs::create_dir(&source).unwrap();
        junction(&source, &target).unwrap();
        let source_identity = identity(&source).unwrap();
        let source_link = fs::read_link(&source).unwrap();
        let before = snapshot(&p);
        run(&p, true, None).unwrap();
        let own = p.codex_qb_home.join("skills");
        assert!(reparse(&own).unwrap());
        let logical = fs::read_link(&own).unwrap();
        assert!(target_same(&logical, &source));
        assert!(!target_same(&logical, &target));
        let m = manifest(&p);
        assert_eq!(
            m.entries
                .iter()
                .find(|e| e.path == own)
                .unwrap()
                .target
                .as_ref(),
            Some(&source)
        );
        unwire(&p, true, false).unwrap();
        assert!(!own.exists());
        assert!(reparse(&source).unwrap());
        assert_eq!(identity(&source).unwrap(), source_identity);
        assert_eq!(fs::read_link(&source).unwrap(), source_link);
        assert_eq!(fs::read(&marker).unwrap(), b"skills");
        assert_eq!(snapshot(&p), before);
        fs::remove_dir(source).unwrap(); // unlink only the fixture's original junction
    }
    #[test]
    fn r31_dry_run_names_created_home_preserves_settings_and_exact_claude_json() {
        let (_dir, p) = fixture();
        let source = fs::read_to_string(&p.codex_config).unwrap();
        let harmless = "service_tier = 'fast'\nlog_dir = 'synthetic-log'\nmodel_reasoning_effort = 'high'\napprovals_reviewer = 'user'\nnotify = ['synthetic-notifier']\n";
        fs::write(
            &p.codex_config,
            format!(
                "{harmless}{source}\n[projects.'C:/synthetic-project/auth-demo']\ntrust_level = 'trusted'\n"
            ),
        )
        .unwrap();
        let before = snapshot(&p);
        let report =
            claude_run(&p, false, CodexMode::Dedicated, Some(ClaudeMode::Dedicated)).unwrap();
        let text = output(&report);
        assert!(report.diff.contains(&format!(
            "--- {} (원본, 바뀌지 않음)",
            p.codex_config.display()
        )));
        assert!(report.diff.contains(&format!(
            "+++ {} (새로 만듦)",
            p.codex_qb_home.join("config.toml").display()
        )));
        assert!(
            !report
                .diff
                .contains(&format!("+++ {} (연결 후)", p.codex_config.display()))
        );
        let expected = "+{\"env\":{\"ANTHROPIC_BASE_URL\":\"http://127.0.0.1:10200\",\"ANTHROPIC_AUTH_TOKEN\":\"<client key>\",\"CLAUDE_CODE_DISABLE_TERMINAL_TITLE\":\"1\"}}";
        assert!(report.diff.iter().any(|line| line == expected), "{text}");
        let preview: Value = serde_json::from_str(&expected[1..]).unwrap();
        assert_eq!(preview["env"]["ANTHROPIC_AUTH_TOKEN"], "<client key>");
        assert_eq!(
            preview["env"]["ANTHROPIC_BASE_URL"],
            "http://127.0.0.1:10200"
        );
        for line in harmless.lines() {
            assert!(text.contains(line), "hidden harmless setting: {line}");
        }
        // Unchanged project settings may fall outside the diff's context.
        let config = String::from_utf8(config_bytes(&p, 10200).unwrap()).unwrap();
        assert!(config.contains("[projects.'C:/synthetic-project/auth-demo']"));
        assert!(config.contains("trust_level = 'trusted'"));
        for secret in [KEY, SECRET] {
            assert!(!text.contains(secret));
        }
        assert_eq!(before, snapshot(&p));
        assert!(!p.journal().exists());
        assert!(!p.codex_qb_home.exists());
        assert!(!claude_home(&p).unwrap().exists());
        println!("R31_SAMPLE_BEGIN\n{text}\nR31_SAMPLE_END");
    }

    #[test]
    fn short_strings_do_not_corrupt_preview_keys_endpoint_or_redaction_markers() {
        let (_dir, p) = fixture();
        let long = format!("{SECRET}-quote\"-backslash\\-line\n한글-secret-end");
        let extra = format!(
            "short = ['a', 'e', 'd', 'v1']\npayload_secret = {}\n# {SECRET}\n",
            toml_edit::value(long.as_str())
        );
        let source = fs::read_to_string(&p.codex_config).unwrap();
        fs::write(&p.codex_config, format!("{extra}{source}")).unwrap();
        let json = serde_json::json!({"env":{"ANTHROPIC_AUTH_TOKEN":"a"},
            "nested":{"short":["a","e","d","v1"],"payload_secret":long},"unchanged":"e"});
        fs::write(
            &p.claude_settings,
            serde_json::to_vec_pretty(&json).unwrap(),
        )
        .unwrap();
        let source_before = snapshot(&p);
        let report = run(&p, false, None).unwrap();
        let text = output(&report);
        assert!(text.contains("openai_base_url"));
        assert!(text.contains("log_dir"));
        assert!(text.contains("http://127.0.0.1:10200/v1"));
        assert!(text.contains("<redacted>"));
        assert!(!text.contains("<red<"));
        assert!(!text.contains("<redacted><redacted>"));
        assert!(!text.contains(SECRET));
        assert!(!text.contains(&long));
        let escaped = serde_json::to_string(&long).unwrap();
        assert!(!text.contains(&escaped[1..escaped.len() - 1]));
        assert!(text.len() < 32 * 1024);
        // Only short credentials are hidden. Harmless short values remain visible.
        let mut patterns = Vec::new();
        json_strings(&json, &mut patterns);
        toml_strings(parse_config(&p).unwrap().as_item(), &mut patterns);
        assert!(!patterns.iter().any(|pattern| pattern == "a"));
        assert_eq!(redact_once("\"a\"", &patterns), "\"<redacted>\"");
        assert_eq!(redact_once("'a'", &patterns), "'a'");
        for short in ["e", "d", "v1"] {
            let quoted = serde_json::to_string(short).unwrap();
            assert_eq!(redact_once(&quoted, &patterns), quoted);
        }
        assert!(!p.journal().exists());
        assert!(!p.codex_qb_home.exists());
        assert_eq!(source_before, snapshot(&p));
    }
    #[test]
    fn redaction_is_single_pass_longest_first_and_preserves_utf8_boundaries() {
        let patterns = ["secret", "secret-longer", "redacted"].map(str::to_owned);
        assert_eq!(
            redact_once("한글é secret-longer secret 😀", &patterns),
            "한글é <redacted> <redacted> 😀"
        );
        let mut collected = Vec::new();
        let multiline = "long-multiline\ncredential-한글";
        string_patterns(multiline, &mut collected);
        let quoted = serde_json::to_string(multiline).unwrap();
        let escaped = &quoted[1..quoted.len() - 1];
        assert_eq!(
            redact_once(&format!("{multiline}|{quoted}|{escaped}"), &collected),
            "<redacted>|\"<redacted>\"|<redacted>"
        );
    }
    fn resume_snapshot(p: &CutoverPaths) -> Vec<(PathBuf, String)> {
        let m = manifest(p);
        let paths = std::iter::once(p.journal())
            .chain(std::iter::once(p.claude_settings.clone()))
            .chain(
                m.entries
                    .iter()
                    .flat_map(|e| std::iter::once(e.path.clone()).chain(e.pending.clone())),
            );
        paths
            .map(|path| {
                let state = if !exists(&path).unwrap() {
                    "absent".to_owned()
                } else {
                    let content = if reparse(&path).unwrap() {
                        format!("link:{:?}", fs::read_link(&path).unwrap())
                    } else if path.is_file() {
                        hash_file(&path).unwrap()
                    } else {
                        "directory".to_owned()
                    };
                    format!("{:?}:{content}", identity(&path).unwrap())
                };
                (path, state)
            })
            .collect()
    }
    #[test]
    fn resume_key_or_port_mismatch_refuses_without_mutations_active_or_partial() {
        for mode in [CodexMode::Dedicated, CodexMode::None] {
            for partial in [false, true] {
                for rotate_key in [false, true] {
                    let (_dir, p) = fixture();
                    run(&p, true, Some(mode)).unwrap();
                    if partial {
                        let mut m = manifest(&p);
                        atomic_bytes(&p.claude_settings, &unprotect(&m.claude_original).unwrap())
                            .unwrap();
                        if mode == CodexMode::Dedicated {
                            let e = m
                                .entries
                                .iter_mut()
                                .find(|e| e.path == m.home.join("auth.json"))
                                .unwrap();
                            fs::remove_file(&e.path).unwrap();
                            e.identity = None;
                            e.pending_identity = None;
                            e.done = false;
                        }
                        atomic_json(&p.journal(), &m).unwrap();
                    }
                    let mut options = opts(Some(mode));
                    if rotate_key {
                        fs::write(&p.client_key, "synthetic-rotated-KEY-7738").unwrap();
                    } else {
                        options.data_port = 10291;
                    }
                    let before = resume_snapshot(&p);
                    let error =
                        wire_with_task_query(&p, true, options, &|_| panic!("task backend"))
                            .unwrap_err();
                    let text = format!("{error:#}\n{error:?}");
                    assert!(text.contains("기존 연결의 포트/키"));
                    assert!(text.contains("unwire"));
                    assert!(!text.contains(KEY));
                    assert!(!text.contains("synthetic-rotated-KEY-7738"));
                    assert_eq!(resume_snapshot(&p), before);
                    fs::write(&p.client_key, KEY).unwrap();
                    run(&p, true, Some(mode)).unwrap(); // unchanged saved plan still resumes
                    unwire(&p, true, false).unwrap();
                }
            }
        }
    }
    #[test]
    fn resume_checks_dedicated_payloads_as_well_as_claude_payload() {
        for config in [false, true] {
            let (_dir, p) = fixture();
            run(&p, true, None).unwrap();
            let mut m = manifest(&p);
            let name = if config { "config.toml" } else { "auth.json" };
            let path = m.home.join(name);
            let e = m.entries.iter_mut().find(|e| e.path == path).unwrap();
            let bytes = if config {
                config_bytes(&p, 10291).unwrap()
            } else {
                br#"{"auth_mode":"apikey","OPENAI_API_KEY":"synthetic-other-key"}"#.to_vec()
            };
            e.payload = Some(protect(&bytes).unwrap());
            atomic_json(&p.journal(), &m).unwrap();
            let before = resume_snapshot(&p);
            let error = run(&p, true, None).unwrap_err();
            assert!(error.to_string().contains("기존 연결의 포트/키"));
            assert!(!format!("{error:#}").contains("synthetic-other-key"));
            assert_eq!(resume_snapshot(&p), before);
        }
    }
    #[test]
    fn retained_home_fresh_plan_accepts_new_key_and_port() {
        let (_dir, p) = fixture();
        run(&p, true, None).unwrap();
        fs::create_dir(p.codex_qb_home.join("sessions")).unwrap();
        fs::write(
            p.codex_qb_home.join("sessions/synthetic.jsonl"),
            "keep history",
        )
        .unwrap();
        unwire(&p, true, false).unwrap();
        assert!(manifest(&p).retained);
        fs::write(&p.client_key, "synthetic-fresh-key-7738").unwrap();
        let options = WireOptions {
            data_port: 10291,
            ..opts(Some(CodexMode::Dedicated))
        };
        wire_with_task_query(&p, true, options, &|_| panic!("task backend")).unwrap();
        let auth: Value =
            serde_json::from_slice(&fs::read(p.codex_qb_home.join("auth.json")).unwrap()).unwrap();
        assert_eq!(
            auth["OPENAI_API_KEY"].as_str(),
            Some("synthetic-fresh-key-7738")
        );
        let config = fs::read_to_string(p.codex_qb_home.join("config.toml"))
            .unwrap()
            .parse::<DocumentMut>()
            .unwrap();
        assert_eq!(
            config["openai_base_url"].as_str(),
            Some("http://127.0.0.1:10291/v1")
        );
        unwire(&p, true, false).unwrap();
        assert_eq!(
            fs::read_to_string(p.codex_qb_home.join("sessions/synthetic.jsonl")).unwrap(),
            "keep history"
        );
    }
    #[test]
    fn initial_claude_bom_crlf_wire_resume_unwire_roundtrip_is_byte_exact() {
        for mode in [CodexMode::Dedicated, CodexMode::None] {
            let (_dir, p) = fixture();
            let original = b"\xef\xbb\xbf{\r\n  \"keep-first\" : true,\r\n  \"env\" : {\"ANTHROPIC_BASE_URL\":\"old-url\", \"ANTHROPIC_AUTH_TOKEN\":\"old-token\"},\r\n  \"keep-last\" : [1, 2]\r\n}\r\n";
            fs::write(&p.claude_settings, original).unwrap();
            run(&p, true, Some(mode)).unwrap();
            let m = manifest(&p);
            assert_eq!(unprotect(&m.claude_original).unwrap(), original);
            let installed = fs::read(&p.claude_settings).unwrap();
            assert!(installed.starts_with(b"\xef\xbb\xbf"));
            assert!(!installed[3..].starts_with(b"\xef\xbb\xbf"));
            assert!(installed.ends_with(b"\r\n"));
            assert_eq!(hash_bytes(&installed), m.claude_after);
            run(&p, true, Some(mode)).unwrap(); // saved BOM payload is also semantically valid
            unwire(&p, true, false).unwrap();
            assert_eq!(fs::read(&p.claude_settings).unwrap(), original);
        }
    }
    #[test]
    fn npm_appdata_fallback_is_path_only_and_none_default_do_not_require_npm() {
        let (dir, mut p) = fixture();
        let fallback = CutoverPaths::npm_dir_for(dir.path(), None);
        assert_eq!(fallback, dir.path().join("AppData/Roaming/npm"));
        let custom = dir.path().join("custom-roaming");
        assert_eq!(
            CutoverPaths::npm_dir_for(dir.path(), Some(custom.clone())),
            custom.join("npm")
        );
        p.npm_dir = fallback.clone();
        assert!(!fallback.exists());
        run(&p, false, Some(CodexMode::None)).unwrap();
        fs::write(
            &p.codex_auth,
            r#"{"auth_mode":"apikey","OPENAI_API_KEY":"synthetic-default-key"}"#,
        )
        .unwrap();
        run(&p, false, Some(CodexMode::Default)).unwrap();
        assert!(!fallback.exists());
        assert!(!p.journal().exists());
        assert!(run(&p, false, Some(CodexMode::Dedicated)).is_err());
    }
    #[test]
    fn new_summary_mode_labels_are_korean() {
        let (_dir, p) = fixture();
        for (mode, label) in [
            (CodexMode::Dedicated, "별도 홈"),
            (CodexMode::None, "연결 안 함"),
        ] {
            let report = run(&p, false, Some(mode)).unwrap();
            let summary = report.summary.join("\n");
            assert!(summary.contains(&format!("Codex {label}, Claude 연결 계획")));
            assert!(!summary.contains("Dedicated"));
            assert!(!summary.contains("None"));
        }
    }
    #[test]
    fn builtin_explicit_openai_selector_is_preserved_without_a_custom_override() {
        let (_dir, p) = fixture();
        for custom_cpa in [false, true] {
            let extra = if custom_cpa {
                "[model_providers.openai]\nbase_url = 'http://localhost:10100/v1'\n"
            } else {
                ""
            };
            let source = format!(
                "# selector stays explicit\nmodel_provider = 'openai' # keep selector comment\nopenai_base_url = 'http://127.0.0.1:10100/v1'\n{extra}"
            );
            fs::write(&p.codex_config, &source).unwrap();
            fs::write(&p.codex_auth, r#"{"auth_mode":"apikey"}"#).unwrap();
            assert_eq!(
                resolve_codex_mode(&p, &opts(None)).unwrap(),
                CodexMode::Default
            );
            let derived = String::from_utf8(config_bytes(&p, 10200).unwrap()).unwrap();
            let doc = derived.parse::<DocumentMut>().unwrap();
            assert_eq!(doc["model_provider"].as_str(), Some("openai"));
            assert!(derived.contains("# keep selector comment"));
            assert_eq!(
                doc["openai_base_url"].as_str(),
                Some("http://127.0.0.1:10200/v1")
            );
            assert!(
                doc.get("model_providers")
                    .and_then(|providers| providers.get("openai"))
                    .is_none()
            );
            assert_eq!(fs::read_to_string(&p.codex_config).unwrap(), source);
        }
    }
    #[test]
    fn selected_openai_override_is_checked_for_explicit_implicit_and_removed_cpa_selectors() {
        let (_dir, p) = fixture();
        fs::write(&p.codex_auth, r#"{"auth_mode":"apikey"}"#).unwrap();
        for explicit in [false, true] {
            for missing_base in [false, true] {
                let selector = if explicit {
                    "model_provider = 'openai'\n"
                } else {
                    ""
                };
                let override_value = if missing_base {
                    "name = 'custom openai'\n"
                } else {
                    "base_url = 'https://example.invalid/v1'\n"
                };
                let source = format!(
                    "{selector}openai_base_url = 'http://127.0.0.1:10100/v1'\n[model_providers.openai]\n{override_value}"
                );
                fs::write(&p.codex_config, &source).unwrap();
                assert_eq!(
                    resolve_codex_mode(&p, &opts(None)).unwrap(),
                    CodexMode::Dedicated
                );
                let error = run(&p, false, Some(CodexMode::Dedicated)).unwrap_err();
                assert!(error.to_string().contains("우회"));
                assert_eq!(fs::read_to_string(&p.codex_config).unwrap(), source);
                assert!(!p.journal().exists());
                assert!(!p.codex_qb_home.exists());
            }
        }
        fs::write(&p.codex_config, "model_provider = 'cliproxyapi'\n[model_providers.cliproxyapi]\nbase_url = 'http://127.0.0.1:10100/v1'\n[model_providers.openai]\nbase_url = 'https://example.invalid/v1'\n").unwrap();
        assert!(config_bytes(&p, 10200).is_err()); // removing CPA would select the conflicting implicit openai
        fs::write(&p.codex_config, "openai_base_url = 'https://example.invalid/v1'\n[model_providers.openai]\nbase_url = 'http://127.0.0.1:10100/v1'\n").unwrap();
        assert_eq!(
            resolve_codex_mode(&p, &opts(None)).unwrap(),
            CodexMode::Default
        );
        assert!(config_bytes(&p, 10200).is_ok()); // implicit CPA override is removed, restoring builtin openai
    }
    fn claude_options(codex: CodexMode, claude: Option<ClaudeMode>) -> WireOptions {
        WireOptions {
            codex_mode: Some(codex),
            claude_mode: claude,
            ..WireOptions::default()
        }
    }
    fn claude_run(
        p: &CutoverPaths,
        apply: bool,
        codex: CodexMode,
        claude: Option<ClaudeMode>,
    ) -> Result<Report> {
        wire_with_task_query(p, apply, claude_options(codex, claude), &|_| {
            panic!("unrequested task backend")
        })
    }
    #[test]
    fn claude_default_is_dedicated_but_old_journals_are_legacy() {
        let (_dir, p) = fixture();
        assert_eq!(ClaudeMode::default(), ClaudeMode::Dedicated);
        assert_eq!(
            resolve_claude_mode(&p, &WireOptions::default()).unwrap(),
            ClaudeMode::Dedicated
        );
        fs::create_dir_all(p.journal().parent().unwrap()).unwrap();
        for bytes in [r#"{"schema":1}"#, r#"{"schema":3,"mode":"none"}"#] {
            fs::write(p.journal(), bytes).unwrap();
            assert_eq!(
                resolve_claude_mode(&p, &WireOptions::default()).unwrap(),
                ClaudeMode::Default
            );
        }
        fs::write(p.journal(), r#"{"schema":3,"claude_mode":"none"}"#).unwrap();
        assert_eq!(
            resolve_claude_mode(&p, &WireOptions::default()).unwrap(),
            ClaudeMode::None
        );
        fs::write(
            p.journal(),
            r#"{"schema":3,"claude_mode":"private-bad-mode"}"#,
        )
        .unwrap();
        assert!(
            !resolve_claude_mode(&p, &WireOptions::default())
                .unwrap_err()
                .to_string()
                .contains("private-bad-mode")
        );
        assert_eq!(
            resolve_claude_mode(
                &p,
                &claude_options(CodexMode::None, Some(ClaudeMode::Dedicated))
            )
            .unwrap(),
            ClaudeMode::Dedicated
        );
    }
    #[test]
    fn claude_path_lookup_is_injected_ordered_and_never_executes() {
        let (dir, p) = fixture();
        let first = dir.path().join("first bin");
        fs::create_dir(&first).unwrap();
        fs::write(first.join("claude.exe"), "not executable").unwrap();
        fs::write(first.join("claude.cmd"), "not executable").unwrap();
        let path = std::env::join_paths([&first, &p.npm_dir]).unwrap();
        assert_eq!(
            resolve_claude_command(Some(&path), Some(std::ffi::OsStr::new(".CMD;.EXE")))
                .map(|p| normal_path(&p)),
            Some(
                normal_path(&first.join("claude.cmd"))
                    .trim_start_matches(r"\\?\")
                    .to_owned()
            )
        );
        assert_eq!(
            resolve_claude_command(Some(&path), Some(std::ffi::OsStr::new(".EXE;.CMD")))
                .map(|p| normal_path(&p)),
            Some(
                normal_path(&first.join("claude.exe"))
                    .trim_start_matches(r"\\?\")
                    .to_owned()
            )
        );
        assert!(resolve_claude_command(None, None).is_none());
        assert!(resolve_claude_command(Some(std::ffi::OsStr::new(".;relative")), None).is_none());
        assert!(claude_launcher(&dir.path().join("bad%name/claude.cmd")).is_err());
        assert!(claude_launcher(&dir.path().join("bad!name/claude.cmd")).is_err());
    }
    #[test]
    fn claude_dedicated_exact_payload_launcher_preview_roundtrip_and_untouched_sources() {
        let (_dir, p) = fixture();
        let before = snapshot(&p);
        let home = claude_home(&p).unwrap();
        let claude_before = fs::read(&p.claude_settings).unwrap();
        let preview = claude_run(&p, false, CodexMode::None, None).unwrap();
        assert!(!home.exists());
        assert!(!p.journal().exists());
        assert!(output(&preview).contains("--settings"));
        for secret in [KEY, SECRET] {
            assert!(!output(&preview).contains(secret));
        }
        let report = claude_run(&p, true, CodexMode::None, None).unwrap();
        assert!(!output(&report).contains(KEY));
        let expected = serde_json::json!({"env":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:10200","ANTHROPIC_AUTH_TOKEN":KEY,"CLAUDE_CODE_DISABLE_TERMINAL_TITLE":"1"}});
        assert_eq!(
            fs::read(home.join("settings.json")).unwrap(),
            serde_json::to_vec(&expected).unwrap()
        );
        let launcher = fs::read_to_string(p.npm_dir.join("claude-qb.cmd")).unwrap();
        assert!(launcher.contains("setlocal DisableDelayedExpansion\r\n"));
        assert!(launcher.contains(&format!(
            "/s /c ^\"\"{}\" launch-client --command \"{}\" --settings \"%USERPROFILE%\\.claude-qb\\settings.json\" -- %*^\"\r\n",
            std::env::current_exe().unwrap().display(),
            p.claude_command.as_ref().unwrap().display()
        )));
        assert_eq!(before, snapshot(&p));
        assert_eq!(claude_before, fs::read(&p.claude_settings).unwrap());
        assert_private_claude_acl(&home, true);
        assert_private_claude_acl(&home.join("settings.json"), false);
        claude_run(&p, true, CodexMode::None, None).unwrap();
        unwire(&p, true, false).unwrap();
        assert!(!home.exists());
        assert!(!p.npm_dir.join("claude-qb.cmd").exists());
        assert_eq!(before, snapshot(&p));
        assert_eq!(claude_before, fs::read(&p.claude_settings).unwrap());
    }
    #[test]
    fn claude_modes_are_independent_and_none_never_reads_claude_inputs() {
        for codex in [CodexMode::Default, CodexMode::Dedicated, CodexMode::None] {
            for claude in [ClaudeMode::Default, ClaudeMode::Dedicated, ClaudeMode::None] {
                let (_dir, mut p) = fixture();
                if codex == CodexMode::Default {
                    fs::write(
                        &p.codex_auth,
                        r#"{"auth_mode":"apikey","OPENAI_API_KEY":"old"}"#,
                    )
                    .unwrap();
                }
                if claude == ClaudeMode::None {
                    fs::remove_file(&p.claude_settings).unwrap();
                    p.claude_command = None;
                }
                if codex == CodexMode::None && claude == ClaudeMode::None {
                    assert!(claude_run(&p, true, codex, Some(claude)).is_err());
                    assert!(!p.journal().exists());
                    continue;
                }
                let config = fs::read(&p.codex_config).unwrap();
                let auth = fs::read(&p.codex_auth).unwrap();
                claude_run(&p, false, codex, Some(claude)).unwrap();
                claude_run(&p, true, codex, Some(claude)).unwrap();
                if codex != CodexMode::Default || claude != ClaudeMode::Default {
                    claude_run(&p, true, codex, None).unwrap();
                }
                super::super::unwire(&p, true, false).unwrap();
                assert_eq!(fs::read(&p.codex_config).unwrap(), config);
                assert_eq!(fs::read(&p.codex_auth).unwrap(), auth);
                if claude == ClaudeMode::None {
                    assert!(!p.claude_settings.exists());
                }
            }
        }
    }
    #[test]
    fn claude_creation_and_publication_crashes_recover_with_unknown_scratch_preserved() {
        for name in ["home", "settings.json", "launcher"] {
            for stage in ["after-create", "after-publish"] {
                for resume in [false, true] {
                    let (_dir, p) = fixture();
                    let home = claude_home(&p).unwrap();
                    let path = match name {
                        "home" => home.clone(),
                        "launcher" => p.npm_dir.join("claude-qb.cmd"),
                        n => home.join(n),
                    };
                    INTERRUPT.with(|s| *s.borrow_mut() = Some((path.clone(), stage)));
                    assert!(claude_run(&p, true, CodexMode::None, None).is_err());
                    let m = manifest(&p);
                    let e = m.entries.iter().find(|e| e.path == path).unwrap();
                    let scratch = pending_path(e);
                    let marker = if stage == "after-create" {
                        let marker = if name == "home" {
                            scratch.join("unknown")
                        } else {
                            scratch.clone()
                        };
                        fs::write(&marker, "unowned").unwrap();
                        Some(marker)
                    } else {
                        None
                    };
                    if resume {
                        claude_run(&p, true, CodexMode::None, None).unwrap();
                    }
                    unwire(&p, true, false).unwrap();
                    if let Some(marker) = marker {
                        assert_eq!(fs::read_to_string(marker).unwrap(), "unowned");
                    }
                }
            }
        }
    }
    #[test]
    fn claude_unknown_paths_modes_command_changes_and_resume_key_mismatch_refuse() {
        let (_dir, p) = fixture();
        claude_run(&p, true, CodexMode::None, None).unwrap();
        assert!(claude_run(&p, true, CodexMode::None, Some(ClaudeMode::None)).is_err());
        fs::write(&p.client_key, "different-key").unwrap();
        assert!(claude_run(&p, true, CodexMode::None, None).is_err());
        fs::write(&p.client_key, KEY).unwrap();
        fs::remove_file(p.claude_command.as_ref().unwrap()).unwrap();
        assert!(claude_run(&p, true, CodexMode::None, None).is_err());
        let mut m = manifest(&p);
        let original = fs::read(p.journal()).unwrap();
        m.entries[1].path = p.claude_settings.clone();
        atomic_json(&p.journal(), &m).unwrap();
        assert!(unwire(&p, true, true).is_err());
        fs::write(p.journal(), original).unwrap();
        // Removal does not depend on the continued availability of Claude.
        unwire(&p, true, false).unwrap();
    }
    #[test]
    fn claude_changed_payload_requires_force_and_replacement_identity_is_never_adopted() {
        for replace in [false, true] {
            let (_dir, p) = fixture();
            claude_run(&p, true, CodexMode::None, None).unwrap();
            let path = claude_home(&p).unwrap().join("settings.json");
            if replace {
                fs::rename(&path, path.with_extension("kept")).unwrap();
            }
            fs::write(&path, "edited").unwrap();
            assert!(unwire(&p, true, false).is_err());
            if replace {
                assert!(unwire(&p, true, true).is_err());
                assert_eq!(fs::read_to_string(path).unwrap(), "edited");
            } else {
                unwire(&p, true, true).unwrap();
                assert!(!path.exists());
            }
        }
    }
    /// Native DACL inspection only: no external command and no ambient profile.
    fn assert_private_claude_acl(path: &Path, directory: bool) {
        use std::os::windows::ffi::OsStrExt;
        use windows::{
            Win32::{
                Foundation::{CloseHandle, HANDLE},
                Security::{
                    ACCESS_ALLOWED_ACE, ACL, DACL_SECURITY_INFORMATION, EqualSid, GetAce,
                    GetFileSecurityW, GetSecurityDescriptorControl, GetSecurityDescriptorDacl,
                    GetTokenInformation, PSECURITY_DESCRIPTOR, PSID, SE_DACL_PROTECTED,
                    TOKEN_QUERY, TOKEN_USER, TokenUser,
                },
                System::Threading::{GetCurrentProcess, OpenProcessToken},
            },
            core::{BOOL, PCWSTR},
        };
        let path = path
            .as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>();
        unsafe {
            let mut size = 0;
            let _ = GetFileSecurityW(
                PCWSTR(path.as_ptr()),
                DACL_SECURITY_INFORMATION.0,
                None,
                0,
                &mut size,
            );
            assert!(size > 0);
            let mut storage = vec![0usize; (size as usize).div_ceil(std::mem::size_of::<usize>())];
            let descriptor = PSECURITY_DESCRIPTOR(storage.as_mut_ptr().cast());
            GetFileSecurityW(
                PCWSTR(path.as_ptr()),
                DACL_SECURITY_INFORMATION.0,
                Some(descriptor),
                size,
                &mut size,
            )
            .ok()
            .unwrap();
            let mut control = 0;
            let mut revision = 0;
            GetSecurityDescriptorControl(descriptor, &mut control, &mut revision).unwrap();
            if directory {
                assert_ne!(control & SE_DACL_PROTECTED.0, 0);
            }
            let mut present = BOOL::default();
            let mut defaulted = BOOL::default();
            let mut acl: *mut ACL = std::ptr::null_mut();
            GetSecurityDescriptorDacl(descriptor, &mut present, &mut acl, &mut defaulted).unwrap();
            assert!(present.as_bool() && !acl.is_null());
            assert_eq!((*acl).AceCount, 1);
            let mut ace = std::ptr::null_mut();
            GetAce(acl, 0, &mut ace).unwrap();
            let ace = &*ace.cast::<ACCESS_ALLOWED_ACE>();
            assert_eq!(ace.Header.AceType, 0);
            if directory {
                assert_eq!(ace.Header.AceFlags & 3, 3);
            }
            assert_eq!(ace.Mask & 0x001f01ff, 0x001f01ff);
            let mut token = HANDLE::default();
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).unwrap();
            let mut size = 0;
            let _ = GetTokenInformation(token, TokenUser, None, 0, &mut size);
            let mut buffer = vec![0usize; (size as usize).div_ceil(std::mem::size_of::<usize>())];
            let result = GetTokenInformation(
                token,
                TokenUser,
                Some(buffer.as_mut_ptr().cast()),
                size,
                &mut size,
            );
            CloseHandle(token).unwrap();
            result.unwrap();
            let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
            EqualSid(
                PSID((&ace.SidStart as *const u32).cast_mut().cast()),
                user.User.Sid,
            )
            .unwrap();
        }
    }

    #[test]
    fn claude_acl_failure_stops_before_any_secret_scratch_or_launcher() {
        let (_dir, p) = fixture();
        let home = claude_home(&p).unwrap();
        INTERRUPT.with(|s| *s.borrow_mut() = Some((home.clone(), "before-acl")));
        let error = claude_run(&p, true, CodexMode::None, None).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Claude 전용 설정 디렉터리 접근 권한을 제한하지 못했습니다"
        );
        assert!(!home.join("settings.json").exists());
        assert!(!p.npm_dir.join("claude-qb.cmd").exists());
        assert!(fs::read_dir(&home).unwrap().next().is_none());
        claude_run(&p, true, CodexMode::None, None).unwrap();
        assert_private_claude_acl(&home, true);
        unwire(&p, true, false).unwrap();
    }
    #[test]
    fn codex_default_claude_none_replacement_publication_recovers_and_restores_sessions() {
        for resume in [false, true] {
            let (dir, mut p) = fixture();
            fs::write(
                &p.codex_auth,
                r#"{"auth_mode":"apikey","OPENAI_API_KEY":"old"}"#,
            )
            .unwrap();
            let session = dir.path().join("session-auth.json");
            fs::write(
                &session,
                r#"{"auth_mode":"apikey","OPENAI_API_KEY":"old-session","keep":1}"#,
            )
            .unwrap();
            p.codex_session_auth.push(session.clone());
            let before = snapshot(&p);
            let original_session = fs::read(&session).unwrap();
            INTERRUPT.with(|s| *s.borrow_mut() = Some((p.codex_config.clone(), "after-publish")));
            assert!(claude_run(&p, true, CodexMode::Default, Some(ClaudeMode::None)).is_err());
            if resume {
                claude_run(&p, true, CodexMode::Default, None).unwrap();
            }
            unwire(&p, true, false).unwrap();
            assert_eq!(snapshot(&p), before);
            assert_eq!(fs::read(session).unwrap(), original_session);
        }
    }
    #[test]
    fn codex_default_claude_none_force_restores_owned_values_preserving_user_edits() {
        let (_dir, p) = fixture();
        fs::write(
            &p.codex_auth,
            r#"{"auth_mode":"apikey","OPENAI_API_KEY":"old"}"#,
        )
        .unwrap();
        claude_run(&p, true, CodexMode::Default, Some(ClaudeMode::None)).unwrap();
        let mut config = fs::read_to_string(&p.codex_config).unwrap();
        config.push_str("\nuser_added = true\n");
        fs::write(&p.codex_config, config).unwrap();
        assert!(unwire(&p, true, false).is_err());
        unwire(&p, true, true).unwrap();
        let text = fs::read_to_string(&p.codex_config).unwrap();
        assert!(text.contains("user_added = true"));
        assert!(!text.contains("10200"));
        assert!(text.contains(SECRET));
    }
    #[test]
    fn forced_codex_auth_restore_preserves_bom_crlf_spacing_order_and_nested_keys() {
        let (_dir, p) = fixture();
        let original = b"\xef\xbb\xbf{\r\n  \"keep\" : {\"OPENAI_API_KEY\":\"nested-old\"},\r\n  \"auth_mode\" : \"apikey\",\r\n  \"OPENAI_API_KEY\" : \"old-root\"\r\n}\r\n";
        fs::write(&p.codex_auth, original).unwrap();
        claude_run(&p, true, CodexMode::Default, Some(ClaudeMode::None)).unwrap();
        let changed = b"\xef\xbb\xbf{\r\n  \"keep\" : {\"OPENAI_API_KEY\":\"nested-user-edit\"},\r\n  \"auth_mode\" : \"apikey\",\r\n  \"OPENAI_API_KEY\" : \"changed-root\",\r\n  \"user_added\" : [ 1,  2 ]\r\n}\r\n";
        fs::write(&p.codex_auth, changed).unwrap();
        let expected = String::from_utf8(changed.to_vec())
            .unwrap()
            .replace("changed-root", "old-root")
            .into_bytes();
        unwire(&p, true, true).unwrap();
        assert!(
            fs::read(&p.codex_auth).unwrap() == expected,
            "forced auth restore changed unrelated bytes"
        );
    }
    #[test]
    fn forced_codex_auth_root_patch_handles_missing_and_nonstring_owned_members() {
        for (before, current, expected) in [
            (
                r#"{}"#,
                r#"{"auth_mode":"apikey","OPENAI_API_KEY":"added","keep" : [ 1, 2 ]}"#,
                r#"{"keep" : [ 1, 2 ]}"#,
            ),
            (
                r#"{"auth_mode":"apikey"}"#,
                r#"{"keep" : [ 1, 2 ],"OPENAI_API_KEY":"added","auth_mode":"apikey"}"#,
                r#"{"keep" : [ 1, 2 ],"auth_mode":"apikey"}"#,
            ),
            (
                r#"{}"#,
                r#"{"keep":true,"auth_mode":"apikey","OPENAI_API_KEY":"added"}"#,
                r#"{"keep":true}"#,
            ),
            (
                r#"{}"#,
                r#"{"auth_mode":"apikey","OPENAI_API_KEY":"added"}"#,
                r#"{}"#,
            ),
            (
                r#"{"auth_mode":"apikey","OPENAI_API_KEY":"before"}"#,
                " \r\n{ \"keep\" : { \"auth_mode\":\"nested\" } }\r\n",
                " \r\n{ \"keep\" : { \"auth_mode\":\"nested\" },\"auth_mode\":\"apikey\",\"OPENAI_API_KEY\":\"before\" }\r\n",
            ),
            (
                r#"{"auth_mode":"apikey","OPENAI_API_KEY":null}"#,
                r#"{"auth_mode":false,"OPENAI_API_KEY":[1],"keep":"same"}"#,
                r#"{"auth_mode":"apikey","OPENAI_API_KEY":null,"keep":"same"}"#,
            ),
        ] {
            assert!(
                restore_codex_auth_text(before.as_bytes(), current).unwrap() == expected,
                "unrelated auth text changed"
            );
        }
    }
    #[test]
    fn claude_dedicated_does_not_require_default_settings_and_unknown_home_content_survives() {
        let (_dir, p) = fixture();
        fs::remove_file(&p.claude_settings).unwrap();
        claude_run(&p, true, CodexMode::None, None).unwrap();
        let home = claude_home(&p).unwrap();
        let unknown = home.join("unknown");
        fs::write(&unknown, "keep").unwrap();
        unwire(&p, true, false).unwrap();
        assert_eq!(fs::read_to_string(&unknown).unwrap(), "keep");
        claude_run(&p, true, CodexMode::None, None).unwrap();
        unwire(&p, true, false).unwrap();
        assert_eq!(fs::read_to_string(unknown).unwrap(), "keep");
        assert!(!p.claude_settings.exists());
    }

    // R3.2 candidate tests: SYNTHETIC, UNRUN. Merge the helper/launcher worker
    // first. Tests call only fixture paths; they never launch the wrappers.
    fn r81_old_r32_codex_launcher() -> Vec<u8> {
        // CALL reparses percent/carets. Protect only the child command's outer
        // quotes from this parser, retaining the forwarded argument quotes.
        concat!(
            "@echo off\r\n",
            "setlocal DisableDelayedExpansion\r\n",
            "rem quota-baton dedicated Codex home\r\n",
            "set \"ERRORLEVEL=\"\r\n",
            "for /f \"tokens=2 delims=:\" %%P in ('chcp') do set \"QB_CODEPAGE=%%P\"\r\n",
            "chcp 65001 >nul\r\n",
            "for %%I in (.) do set \"QB_LAUNCHER_FOLDER=%%~nxI\"\r\n",
            "setlocal EnableDelayedExpansion\r\n",
            "title codex-qb · !QB_LAUNCHER_FOLDER!\r\n",
            "endlocal\r\n",
            "set \"CODEX_HOME=%USERPROFILE%\\.codex-acct\\qb\"\r\n",
            "\"%SystemRoot%\\System32\\cmd.exe\" /d /v:off /s /c ^\"\"%APPDATA%\\npm\\codex.cmd\" %*^\"\r\n",
            "set \"QB_EXIT=%errorlevel%\"\r\n",
            "chcp %QB_CODEPAGE% >nul\r\n",
            "endlocal & exit /b %QB_EXIT%\r\n",
        )
        .as_bytes()
        .to_vec()
    }

    fn r32_old_install(p: &CutoverPaths) {
        claude_run(p, true, CodexMode::Dedicated, Some(ClaudeMode::Dedicated)).unwrap();
        let config = p.codex_qb_home.join("config.toml");
        let mut doc = fs::read_to_string(&config)
            .unwrap()
            .parse::<DocumentMut>()
            .unwrap();
        if let Some(tui) = doc
            .get_mut("tui")
            .and_then(toml_edit::Item::as_table_like_mut)
        {
            tui.remove("terminal_title");
        }
        // These extras existed in the owned R3 file, not in its default source.
        doc["r32_extra"] = toml_edit::value("current-dedicated-only");
        fs::write(&config, doc.to_string()).unwrap();
        let qi_config =
            image_home::config_bytes(doc.to_string().as_bytes(), &p.codex_qb_home).unwrap();
        fs::write(
            image_home::path(&p.codex_qb_home)
                .unwrap()
                .join("config.toml"),
            qi_config,
        )
        .unwrap();
        let settings = claude_home(p).unwrap().join("settings.json");
        let mut json: Value = serde_json::from_slice(&fs::read(&settings).unwrap()).unwrap();
        json["env"]
            .as_object_mut()
            .unwrap()
            .remove("CLAUDE_CODE_DISABLE_TERMINAL_TITLE");
        json["r32_extra"] = serde_json::json!({"current": true});
        fs::write(&settings, serde_json::to_vec_pretty(&json).unwrap()).unwrap();
        fs::write(
            p.npm_dir.join("codex-qb.cmd"),
            b"@echo off\r\nrem synthetic old R3 Codex wrapper\r\n",
        )
        .unwrap();
        fs::write(
            p.npm_dir.join("claude-qb.cmd"),
            b"@echo off\r\nrem synthetic old R3 Claude wrapper\r\n",
        )
        .unwrap();
        let mut m = manifest(p);
        for e in &mut m.entries {
            if e.kind == Kind::File {
                let bytes = fs::read(&e.path).unwrap();
                e.hash = hash_bytes(&bytes);
                e.payload = Some(protect(&bytes).unwrap());
                e.identity = Some(identity(&e.path).unwrap());
            }
        }
        // Emit the old schema-3 shape, exercising serde defaults explicitly.
        let mut old = serde_json::to_value(m).unwrap();
        old.as_object_mut().unwrap().remove("install_completed");
        for e in old["entries"].as_array_mut().unwrap() {
            e.as_object_mut().unwrap().remove("upgrade");
        }
        atomic_json(&p.journal(), &old).unwrap();
    }

    fn r32_run(p: &CutoverPaths, apply: bool, force: bool) -> Result<Report> {
        let mut options = claude_options(CodexMode::Dedicated, Some(ClaudeMode::Dedicated));
        options.force = force;
        wire_with_task_query(p, apply, options, &|_| panic!("upgrade queried tasks"))
    }

    fn r32_owned(p: &CutoverPaths) -> Vec<(PathBuf, Vec<u8>, Identity)> {
        let m = manifest(p);
        m.entries
            .iter()
            .filter(|e| upgrade_path(&m, &e.path).unwrap())
            .map(|e| {
                (
                    e.path.clone(),
                    fs::read(&e.path).unwrap(),
                    identity(&e.path).unwrap(),
                )
            })
            .collect()
    }

    #[test]
    fn r8_claude_same_path_self_update_refreshes_only_on_apply_and_unwires_exact_objects() {
        for legacy in [false, true] {
            for replace in [false, true] {
                let (_dir, p) = fixture();
                if legacy {
                    r32_old_install(&p);
                } else {
                    r32_run(&p, true, false).unwrap();
                }
                let sources = snapshot(&p);
                let old = manifest(&p);
                let command = p.claude_command.as_ref().unwrap();
                let old_id = identity(command).unwrap();
                let held = command.with_extension("previous");
                if replace {
                    // Keep the old inode alive so replacement cannot reuse its ID.
                    fs::rename(command, &held).unwrap();
                }
                fs::write(command, "synthetic-updated-Claude-never-executed").unwrap();
                if replace {
                    assert_ne!(identity(command).unwrap(), old_id);
                } else {
                    assert_eq!(identity(command).unwrap(), old_id);
                }
                let journal = fs::read(p.journal()).unwrap();
                let owned = r32_owned(&p);
                let dry = r32_run(&p, false, false).unwrap();
                assert!(output(&dry).contains(CLAUDE_UPDATED));
                assert_eq!(fs::read(p.journal()).unwrap(), journal);
                assert_eq!(r32_owned(&p), owned);

                let applied = r32_run(&p, true, false).unwrap();
                assert!(output(&applied).contains(CLAUDE_UPDATED));
                let updated = manifest(&p);
                let record = updated.command.as_ref().unwrap();
                assert_eq!(&record.path, command);
                assert_eq!(record.hash, hash_file(command).unwrap());
                assert_eq!(record.identity, identity(command).unwrap());
                assert!(updated.entries.iter().all(|e| &e.path != command));
                if !legacy {
                    // A command-only refresh must not rewrite/adopt owned objects.
                    assert!(applied.changed.is_empty());
                    assert_eq!(r32_owned(&p), owned);
                    assert_eq!(
                        serde_json::to_value(&updated.entries).unwrap(),
                        serde_json::to_value(&old.entries).unwrap()
                    );
                }
                let refreshed = fs::read(p.journal()).unwrap();
                let repeat = r32_run(&p, true, false).unwrap();
                assert!(!output(&repeat).contains(CLAUDE_UPDATED));
                assert!(repeat.changed.is_empty());
                assert_eq!(fs::read(p.journal()).unwrap(), refreshed);

                let unknown = claude_home(&p).unwrap().join("unowned.txt");
                fs::write(&unknown, "preserve unknown").unwrap();
                super::unwire(&p, true, false).unwrap();
                for e in updated.entries.iter().filter(|e| e.kind != Kind::Directory) {
                    assert!(
                        !exists(&e.path).unwrap(),
                        "{} survived unwire",
                        e.path.display()
                    );
                }
                assert_eq!(
                    fs::read_to_string(command).unwrap(),
                    "synthetic-updated-Claude-never-executed"
                );
                assert_eq!(identity(command).unwrap(), record.identity);
                if replace {
                    assert!(held.is_file());
                }
                assert_eq!(fs::read_to_string(unknown).unwrap(), "preserve unknown");
                assert_eq!(snapshot(&p), sources);
            }
        }
    }

    #[test]
    fn r8_claude_changed_resolved_path_missing_and_reparse_still_refuse() {
        for case in ["changed-path", "missing", "reparse", "reparse-parent"] {
            let (_dir, mut p) = fixture();
            r32_run(&p, true, false).unwrap();
            let command = p.claude_command.as_ref().unwrap().clone();
            match case {
                "changed-path" => {
                    let other = p.npm_dir.join("other-claude.cmd");
                    fs::copy(&command, &other).unwrap();
                    // Simulate PATH resolution selecting a different safe file.
                    p.claude_command = Some(other);
                }
                "missing" => fs::remove_file(&command).unwrap(),
                "reparse" => {
                    fs::remove_file(&command).unwrap();
                    fs::create_dir(&command).unwrap();
                    let target = p.qb_home.join("synthetic-target");
                    fs::create_dir(&target).unwrap();
                    junction(&command, &target).unwrap();
                }
                "reparse-parent" => {
                    let saved = p.npm_dir.with_extension("saved");
                    fs::rename(&p.npm_dir, &saved).unwrap();
                    fs::create_dir(&p.npm_dir).unwrap();
                    junction(&p.npm_dir, &saved).unwrap();
                }
                _ => unreachable!(),
            }
            let journal = fs::read(p.journal()).unwrap();
            for apply in [false, true] {
                assert!(r32_run(&p, apply, true).is_err(), "accepted {case}");
                assert_eq!(fs::read(p.journal()).unwrap(), journal);
            }
        }
    }

    #[test]
    fn r8_claude_partial_resume_self_update_collision_preserves_journal() {
        for force in [false, true] {
            let (_dir, p) = fixture();
            let home = claude_home(&p).unwrap();
            INTERRUPT.with(|slot| *slot.borrow_mut() = Some((home.clone(), "after-publish")));
            assert!(r32_run(&p, true, false).is_err());
            assert_eq!(manifest(&p).install_completed, Some(false));
            let original_id = identity(&home).unwrap();
            let held = home.with_extension("original-held");
            fs::rename(&home, &held).unwrap();
            fs::create_dir(&home).unwrap();
            let marker = home.join("unowned.txt");
            fs::write(&marker, "preserve substitute").unwrap();
            let substitute_id = identity(&home).unwrap();
            assert_ne!(substitute_id, original_id);
            let command = p.claude_command.as_ref().unwrap();
            fs::write(command, "synthetic-updated-Claude-never-executed").unwrap();
            let journal = fs::read(p.journal()).unwrap();
            let before = resume_snapshot(&p);
            let dry = r32_run(&p, false, force).unwrap();
            assert!(output(&dry).contains(CLAUDE_UPDATED));
            assert_eq!(fs::read(p.journal()).unwrap(), journal);
            assert_eq!(resume_snapshot(&p), before);
            assert!(r32_run(&p, true, force).is_err());
            assert_eq!(fs::read(p.journal()).unwrap(), journal);
            assert_eq!(resume_snapshot(&p), before);
            assert_eq!(identity(&home).unwrap(), substitute_id);
            assert_eq!(identity(&held).unwrap(), original_id);
            assert_eq!(fs::read_to_string(&marker).unwrap(), "preserve substitute");
            let substitute = home.with_extension("substitute-held");
            fs::rename(&home, &substitute).unwrap();
            fs::rename(&held, &home).unwrap();
            let dry = r32_run(&p, false, force).unwrap();
            assert!(output(&dry).contains(CLAUDE_UPDATED));
            assert_eq!(fs::read(p.journal()).unwrap(), journal);
            let resumed = r32_run(&p, true, force).unwrap();
            assert!(output(&resumed).contains(CLAUDE_UPDATED));
            let m = manifest(&p);
            assert_eq!(m.install_completed, Some(true));
            let record = m.command.as_ref().unwrap();
            assert_eq!(record.hash, hash_file(command).unwrap());
            assert_eq!(record.identity, identity(command).unwrap());
            assert_eq!(identity(&home).unwrap(), original_id);
            assert!(!output(&r32_run(&p, true, force).unwrap()).contains(CLAUDE_UPDATED));
            super::unwire(&p, true, false).unwrap();
            assert_eq!(identity(&substitute).unwrap(), substitute_id);
            assert_eq!(
                fs::read_to_string(substitute.join("unowned.txt")).unwrap(),
                "preserve substitute"
            );
        }
    }

    #[test]
    fn r8_claude_self_update_does_not_refresh_journal_when_upgrade_preflight_refuses() {
        let (_dir, p) = fixture();
        r32_old_install(&p);
        fs::write(p.claude_command.as_ref().unwrap(), "synthetic-update").unwrap();
        let config = p.codex_qb_home.join("config.toml");
        let mut doc = fs::read_to_string(&config)
            .unwrap()
            .parse::<DocumentMut>()
            .unwrap();
        doc["openai_base_url"] = toml_edit::value("http://127.0.0.1:10291/v1");
        fs::write(&config, doc.to_string()).unwrap();
        let journal = fs::read(p.journal()).unwrap();
        let owned = r32_owned(&p);
        for apply in [false, true] {
            assert!(r32_run(&p, apply, true).is_err());
            assert_eq!(fs::read(p.journal()).unwrap(), journal);
            assert_eq!(r32_owned(&p), owned);
        }
    }

    #[test]
    fn r81_upgrade_exact_r32_codex_launcher_is_atomic_idempotent_and_unwires_owned_objects() {
        let (_dir, p) = fixture();
        r32_run(&p, true, false).unwrap();
        let path = p.npm_dir.join("codex-qb.cmd");
        let old_bytes = r81_old_r32_codex_launcher();
        assert!(!String::from_utf8_lossy(&old_bytes).contains("launch-client"));
        fs::write(&path, &old_bytes).unwrap();
        let mut m = manifest(&p);
        let entry = m.entries.iter_mut().find(|e| e.path == path).unwrap();
        entry.hash = hash_bytes(&old_bytes);
        entry.payload = Some(protect(&old_bytes).unwrap());
        entry.identity = Some(identity(&path).unwrap());
        atomic_json(&p.journal(), &m).unwrap();
        let sources = snapshot(&p);
        let before = r32_owned(&p);
        let journal = fs::read(p.journal()).unwrap();
        let dry = r32_run(&p, false, false).unwrap();
        assert_eq!(dry.changed, vec![path.display().to_string()]);
        assert!(output(&dry).contains("launch-client --client codex"));
        assert_eq!(fs::read(p.journal()).unwrap(), journal);
        assert_eq!(r32_owned(&p), before);

        let applied = r32_run(&p, true, false).unwrap();
        assert_eq!(applied.changed, vec![path.display().to_string()]);
        assert_eq!(fs::read(&path).unwrap(), launcher().unwrap());
        let upgraded = manifest(&p);
        for old in &m.entries {
            let new = upgraded
                .entries
                .iter()
                .find(|e| e.path == old.path)
                .unwrap();
            if old.path == path {
                assert_eq!(new.identity, Some(identity(&path).unwrap()));
                assert_eq!(new.hash, hash_file(&path).unwrap());
                assert!(new.upgrade.is_none());
            } else {
                assert_eq!(
                    serde_json::to_value(new).unwrap(),
                    serde_json::to_value(old).unwrap()
                );
            }
        }
        for (name, bytes, id) in &before {
            if *name != path {
                assert_eq!(fs::read(name).unwrap(), *bytes);
                assert_eq!(identity(name).unwrap(), *id);
            }
        }
        let journal = fs::read(p.journal()).unwrap();
        assert!(r32_run(&p, true, false).unwrap().changed.is_empty());
        assert_eq!(fs::read(p.journal()).unwrap(), journal);

        // Force never adopts a same-bytes replacement as launcher ownership.
        let held = path.with_extension("owned-held");
        fs::rename(&path, &held).unwrap();
        let bytes = fs::read(&held).unwrap();
        fs::write(&path, &bytes).unwrap();
        let replacement_id = identity(&path).unwrap();
        assert_ne!(replacement_id, identity(&held).unwrap());
        for force in [false, true] {
            assert!(super::unwire(&p, true, force).is_err());
            // Unwire journals progress per entry; other owned objects may
            // already be removed. The refused launcher must retain its original
            // ownership record so restoring it permits recovery below.
            let recovery = manifest(&p);
            validate_manifest(&p, &recovery).unwrap();
            let recorded = recovery.entries.iter().find(|e| e.path == path).unwrap();
            let owned = upgraded.entries.iter().find(|e| e.path == path).unwrap();
            assert_eq!(
                serde_json::to_value(recorded).unwrap(),
                serde_json::to_value(owned).unwrap()
            );
            assert_eq!(identity(&held).ok(), owned.identity);
            assert_eq!(identity(&path).unwrap(), replacement_id);
            assert_eq!(fs::read(&path).unwrap(), bytes);
        }
        fs::remove_file(&path).unwrap();
        fs::rename(&held, &path).unwrap();
        let unknown = p.npm_dir.join("unowned-r81.txt");
        fs::write(&unknown, "keep unknown").unwrap();
        super::unwire(&p, true, false).unwrap();
        assert!(!path.exists());
        assert!(!p.npm_dir.join("claude-qb.cmd").exists());
        assert!(!p.journal().exists());
        assert_eq!(fs::read_to_string(unknown).unwrap(), "keep unknown");
        assert_eq!(snapshot(&p), sources);
    }

    /// Schema-3 npm install whose codex-qb.cmd was then converted in place
    /// (same file id) to `standalone` bytes.
    fn standalone_fixture(official: bool) -> (tempfile::TempDir, CutoverPaths, PathBuf) {
        let (dir, p) = fixture();
        r32_run(&p, true, false).unwrap();
        let m = manifest(&p);
        assert_eq!(m.schema, 3);
        assert!(m.codex_command.is_none());
        let path = p.npm_dir.join("codex-qb.cmd");
        assert_eq!(fs::read(&path).unwrap(), launcher().unwrap());
        if official {
            let exe = p.official_codex().unwrap();
            fs::create_dir_all(exe.parent().unwrap()).unwrap();
            fs::write(&exe, b"synthetic path fixture, never executed").unwrap();
        }
        (dir, p, path)
    }

    fn convert_in_place(path: &Path, bytes: &[u8]) {
        let id = identity(path).unwrap();
        fs::write(path, bytes).unwrap();
        assert_eq!(identity(path).unwrap(), id, "hand edit keeps the file id");
    }

    fn standalone_bytes() -> Vec<u8> {
        crate::launcher_script::codex_standalone_launcher_bytes(&std::env::current_exe().unwrap())
    }

    #[test]
    fn standalone_launcher_upgrade_keeps_bytes_and_records_the_official_command() {
        let (_dir, p, path) = standalone_fixture(true);
        let bytes = standalone_bytes();
        convert_in_place(&path, &bytes);
        let id = identity(&path).unwrap();
        let journal = fs::read(p.journal()).unwrap();
        let owned = r32_owned(&p);

        // Preview: accepted, no launcher diff, nothing written.
        let dry = r32_run(&p, false, false).unwrap();
        assert!(
            !dry.changed.contains(&path.display().to_string()),
            "{dry:?}"
        );
        assert!(output(&dry).contains(STANDALONE_LAUNCHER));
        assert_eq!(fs::read(p.journal()).unwrap(), journal);
        assert_eq!(r32_owned(&p), owned);
        // A cache lifetime change previews cleanly as well.
        let ttl = WireOptions {
            claude_main_cache_ttl: Some(MainCacheTtl::OneHour),
            ..WireOptions::default()
        };
        wire_with_task_query(&p, false, ttl, &|_| panic!("upgrade queried tasks")).unwrap();
        assert_eq!(fs::read(p.journal()).unwrap(), journal);

        // Apply: launcher untouched, journal names the command and the bytes.
        let applied = r32_run(&p, true, false).unwrap();
        assert!(!applied.changed.contains(&path.display().to_string()));
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(identity(&path).unwrap(), id);
        let m = manifest(&p);
        assert_eq!(m.schema, 3);
        assert_eq!(m.codex_command, p.official_codex());
        let e = m.entries.iter().find(|e| e.path == path).unwrap();
        assert_eq!(e.hash, hash_bytes(&bytes));
        assert_eq!(unprotect(e.payload.as_deref().unwrap()).unwrap(), bytes);
        assert_eq!(e.identity, Some(id));
        assert!(e.upgrade.is_none());
        validate_manifest(&p, &m).unwrap();
        assert_eq!(
            managed_launcher(&p, m.codex_command.as_deref()).unwrap(),
            bytes
        );

        // Idempotent: the next upgrade regenerates the same standalone bytes.
        let journal = fs::read(p.journal()).unwrap();
        let again = r32_run(&p, true, false).unwrap();
        assert!(again.changed.is_empty(), "{again:?}");
        assert!(!output(&again).contains(STANDALONE_LAUNCHER));
        assert_eq!(fs::read(p.journal()).unwrap(), journal);
        assert_eq!(fs::read(&path).unwrap(), bytes);
        // The accepted launcher is still an owned object: unwire removes it.
        super::unwire(&p, true, false).unwrap();
        assert!(!path.exists());
        assert!(!p.journal().exists());
    }

    #[test]
    fn standalone_launcher_any_other_difference_keeps_the_refusal() {
        let other_helper = crate::launcher_script::codex_standalone_launcher_bytes(Path::new(
            r"C:\synthetic\other\quota-baton.exe",
        ));
        let mut extra = standalone_bytes();
        extra.push(b' ');
        let mut cases = vec![
            ("one extra byte", extra),
            ("helper not journaled", other_helper),
        ];
        let mut edited = String::from_utf8(standalone_bytes()).unwrap();
        edited = edited.replace("set \"CODEX_MANAGED_BY_BUN=\"\r\n", "");
        cases.push(("one clear removed", edited.into_bytes()));
        for (case, bytes) in cases {
            let (_dir, p, path) = standalone_fixture(true);
            convert_in_place(&path, &bytes);
            let journal = fs::read(p.journal()).unwrap();
            for apply in [false, true] {
                let error = format!("{:#}", r32_run(&p, apply, false).unwrap_err());
                assert!(error.contains("upgrade-file-preflight"), "{case}: {error}");
            }
            assert_eq!(fs::read(p.journal()).unwrap(), journal, "{case}");
            assert_eq!(fs::read(&path).unwrap(), bytes, "{case}");
        }
        // Same bytes in a replacement file (new id) are not the owned launcher.
        let (_dir, p, path) = standalone_fixture(true);
        fs::remove_file(&path).unwrap();
        fs::write(&path, standalone_bytes()).unwrap();
        let journal = fs::read(p.journal()).unwrap();
        for apply in [false, true] {
            let error = format!("{:#}", r32_run(&p, apply, false).unwrap_err());
            assert!(error.contains("upgrade-file-preflight"), "new id: {error}");
        }
        assert_eq!(fs::read(p.journal()).unwrap(), journal);
    }

    #[test]
    fn standalone_launcher_change_before_the_journal_save_refuses_without_saving() {
        type Change = fn(&Path);
        let cases: [(&str, Change); 2] = [
            ("byte appended in place", |path| {
                let mut bytes = fs::read(path).unwrap();
                bytes.push(b' ');
                convert_in_place(path, &bytes);
            }),
            ("same bytes, new file id", |path| {
                let bytes = fs::read(path).unwrap();
                fs::remove_file(path).unwrap();
                fs::write(path, bytes).unwrap();
            }),
        ];
        for (case, change) in cases {
            let (_dir, p, path) = standalone_fixture(true);
            convert_in_place(&path, &standalone_bytes());
            let journal = fs::read(p.journal()).unwrap();
            let target = path.clone();
            BEFORE_STANDALONE_RECORD
                .with(|hook| *hook.borrow_mut() = Some(Box::new(move || change(&target))));
            let error = format!("{:#}", r32_run(&p, true, false).unwrap_err());
            assert!(error.contains("upgrade-file-preflight"), "{case}: {error}");
            assert_eq!(fs::read(p.journal()).unwrap(), journal, "{case}");
            assert!(manifest(&p).codex_command.is_none(), "{case}");
            BEFORE_STANDALONE_RECORD.with(|hook| assert!(hook.borrow().is_none()));
        }
    }

    #[test]
    fn standalone_launcher_with_an_older_helper_is_recorded_then_rewritten_in_one_apply() {
        let (_dir, p, path) = standalone_fixture(true);
        // The journaled npm launcher names a helper other than this exe.
        let old_helper = p
            .npm_dir
            .parent()
            .unwrap()
            .join("Old Programs/quota-baton/quota-baton.exe");
        assert!(safe_command_path(&old_helper));
        let npm = crate::launcher_script::codex_launcher_bytes(&old_helper);
        convert_in_place(&path, &npm);
        let mut m = manifest(&p);
        let entry = m.entries.iter_mut().find(|e| e.path == path).unwrap();
        entry.hash = hash_bytes(&npm);
        entry.payload = Some(protect(&npm).unwrap());
        atomic_json(&p.journal(), &m).unwrap();
        let converted = crate::launcher_script::codex_standalone_launcher_bytes(&old_helper);
        convert_in_place(&path, &converted);
        let journal = fs::read(p.journal()).unwrap();

        let dry = r32_run(&p, false, false).unwrap();
        assert_eq!(dry.changed, vec![path.display().to_string()]);
        assert!(output(&dry).contains(STANDALONE_LAUNCHER));
        assert_eq!(fs::read(p.journal()).unwrap(), journal);
        assert_eq!(fs::read(&path).unwrap(), converted);

        let applied = r32_run(&p, true, false).unwrap();
        assert_eq!(applied.changed, vec![path.display().to_string()]);
        let current = standalone_bytes();
        assert_ne!(current, converted);
        assert_eq!(fs::read(&path).unwrap(), current);
        let m = manifest(&p);
        assert_eq!(m.schema, 3);
        assert_eq!(m.codex_command, p.official_codex());
        let e = m.entries.iter().find(|e| e.path == path).unwrap();
        assert_eq!(e.hash, hash_bytes(&current));
        assert_eq!(unprotect(e.payload.as_deref().unwrap()).unwrap(), current);
        assert_eq!(e.identity, Some(identity(&path).unwrap()));
        assert!(e.upgrade.is_none() && e.pending.is_none());
        validate_manifest(&p, &m).unwrap();

        let journal = fs::read(p.journal()).unwrap();
        assert!(r32_run(&p, true, false).unwrap().changed.is_empty());
        assert_eq!(fs::read(p.journal()).unwrap(), journal);
    }

    #[test]
    fn standalone_launcher_needs_the_official_command() {
        let (_dir, p, path) = standalone_fixture(false);
        convert_in_place(&path, &standalone_bytes());
        let journal = fs::read(p.journal()).unwrap();
        for apply in [false, true] {
            let error = format!("{:#}", r32_run(&p, apply, false).unwrap_err());
            assert!(error.contains("upgrade-file-preflight"), "{error}");
        }
        assert_eq!(fs::read(p.journal()).unwrap(), journal);
        assert_eq!(fs::read(&path).unwrap(), standalone_bytes());
    }

    #[test]
    fn standalone_launcher_leaves_npm_installs_unchanged() {
        for official in [false, true] {
            let (_dir, p, path) = standalone_fixture(official);
            let journal = fs::read(p.journal()).unwrap();
            let report = r32_run(&p, true, false).unwrap();
            assert!(report.changed.is_empty(), "{report:?}");
            assert!(!output(&report).contains(STANDALONE_LAUNCHER));
            assert_eq!(fs::read(p.journal()).unwrap(), journal);
            assert_eq!(fs::read(&path).unwrap(), launcher().unwrap());
            assert!(manifest(&p).codex_command.is_none());
        }
        // The npm-shim templates are byte-for-byte what they were.
        let (_dir, p) = fixture();
        let npm = managed_launcher(&p, Some(&p.npm_dir.join("codex.cmd"))).unwrap();
        let npm = String::from_utf8(npm).unwrap();
        assert!(!npm.contains("CODEX_MANAGED_") && !npm.contains(":update"));
        assert_eq!(managed_launcher(&p, None).unwrap(), launcher().unwrap());
        // A schema-3 journal may name only the official command.
        let (_dir, p, _) = standalone_fixture(true);
        let mut m = manifest(&p);
        m.codex_command = Some(p.npm_dir.join("codex.cmd"));
        assert!(validate_manifest(&p, &m).is_err());
        m.codex_command = p.official_codex();
        validate_manifest(&p, &m).unwrap();
    }

    #[test]
    fn r32_upgrade_old_r3_preserves_current_extras_and_is_idempotent() {
        let (_dir, p) = fixture();
        r32_old_install(&p);
        let sources = snapshot(&p);
        let auth = fs::read(p.codex_qb_home.join("auth.json")).unwrap();
        let auth_id = identity(&p.codex_qb_home.join("auth.json")).unwrap();
        let before = manifest(&p);
        // The existing key is validated, but default sources are not regenerated.
        fs::write(&p.codex_config, "invalid default-source TOML [").unwrap();
        let report = r32_run(&p, true, false).unwrap();
        assert_eq!(report.changed.len(), 4);
        let m = manifest(&p);
        for e in &m.entries {
            let prior = before
                .entries
                .iter()
                .find(|old| old.path == e.path)
                .unwrap();
            assert_eq!(
                serde_json::to_value(&e.original).unwrap(),
                serde_json::to_value(&prior.original).unwrap()
            );
            if !upgrade_path(&m, &e.path).unwrap() {
                assert_eq!(
                    serde_json::to_value(e).unwrap(),
                    serde_json::to_value(prior).unwrap()
                );
            }
        }
        let config = fs::read_to_string(p.codex_qb_home.join("config.toml")).unwrap();
        let doc = config.parse::<DocumentMut>().unwrap();
        assert!(doc["tui"]["terminal_title"].as_array().unwrap().is_empty());
        assert_eq!(doc["r32_extra"].as_str(), Some("current-dedicated-only"));
        let json: Value = serde_json::from_slice(
            &fs::read(claude_home(&p).unwrap().join("settings.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(json["env"]["CLAUDE_CODE_DISABLE_TERMINAL_TITLE"], "1");
        assert_eq!(json["r32_extra"]["current"], true);
        assert_eq!(fs::read(p.codex_qb_home.join("auth.json")).unwrap(), auth);
        assert_eq!(
            identity(&p.codex_qb_home.join("auth.json")).unwrap(),
            auth_id
        );
        let owned = r32_owned(&p);
        let journal = fs::read(p.journal()).unwrap();
        assert!(r32_run(&p, true, false).unwrap().changed.is_empty());
        assert_eq!(r32_owned(&p), owned);
        assert_eq!(fs::read(p.journal()).unwrap(), journal);
        // Restore synthetic source only so its unchanged companions can be compared.
        fs::write(&p.codex_config, &sources[0]).unwrap();
        assert_eq!(snapshot(&p), sources);
        super::unwire(&p, true, false).unwrap();
        assert!(!p.journal().exists());
        assert!(!p.npm_dir.join("codex-qb.cmd").exists());
        assert!(!p.npm_dir.join("claude-qb.cmd").exists());
    }

    #[test]
    fn r32_upgrade_dry_run_diff_has_no_mutation_or_scratch() {
        let (_dir, p) = fixture();
        r32_old_install(&p);
        let before = r32_owned(&p);
        let journal = fs::read(p.journal()).unwrap();
        let siblings = |dir: &Path| {
            let mut paths = fs::read_dir(dir)
                .unwrap()
                .map(|e| e.unwrap().path())
                .collect::<Vec<_>>();
            paths.sort();
            paths
        };
        let codex_siblings = siblings(&p.codex_qb_home);
        let claude_siblings = siblings(&claude_home(&p).unwrap());
        let npm_siblings = siblings(&p.npm_dir);
        let report = r32_run(&p, false, false).unwrap();
        assert_eq!(report.changed.len(), 4);
        let diff = report.diff.join("\n");
        assert!(diff.contains("terminal_title"));
        assert!(diff.contains("CLAUDE_CODE_DISABLE_TERMINAL_TITLE"));
        assert!(!diff.contains(KEY));
        assert_eq!(r32_owned(&p), before);
        assert_eq!(fs::read(p.journal()).unwrap(), journal);
        assert_eq!(siblings(&p.codex_qb_home), codex_siblings);
        assert_eq!(siblings(&claude_home(&p).unwrap()), claude_siblings);
        assert_eq!(siblings(&p.npm_dir), npm_siblings);
    }

    #[test]
    fn r92_upgrade_config_content_merges_without_force() {
        let (_dir, p) = fixture();
        r32_old_install(&p);
        let config = p.codex_qb_home.join("config.toml");
        let before_id = identity(&config).unwrap();
        let mut text = fs::read_to_string(&config).unwrap();
        text.insert_str(0, "user_extra = 'keep-force-edit'\n");
        fs::write(&config, text).unwrap();
        assert_eq!(identity(&config).unwrap(), before_id);
        r32_run(&p, true, false).unwrap();
        assert!(
            fs::read_to_string(config)
                .unwrap()
                .contains("keep-force-edit")
        );
        super::unwire(&p, true, false).unwrap();
    }

    #[test]
    fn r32_upgrade_force_refuses_same_bytes_substitute() {
        let (_dir, p) = fixture();
        r32_old_install(&p);
        let path = claude_home(&p).unwrap().join("settings.json");
        let bytes = fs::read(&path).unwrap();
        // Keep the old object alive, avoiding file-ID reuse in this test.
        fs::rename(&path, path.with_extension("held-old")).unwrap();
        fs::write(&path, &bytes).unwrap();
        let journal = fs::read(p.journal()).unwrap();
        assert!(r32_run(&p, true, true).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(fs::read(p.journal()).unwrap(), journal);
    }

    #[test]
    fn r92_upgrade_atomic_config_replace_preserves_220_projects_and_user_settings() {
        for force in [false, true] {
            let (_dir, p) = fixture();
            r32_old_install(&p);
            let sources = snapshot(&p);
            let path = p.codex_qb_home.join("config.toml");
            let old_id = identity(&path).unwrap();
            let held = p.qb_home.join("held-r3-config");
            fs::hard_link(&path, &held).unwrap();
            let mut doc = fs::read_to_string(&path)
                .unwrap()
                .parse::<DocumentMut>()
                .unwrap();
            let mut notifications = toml_edit::Array::new();
            notifications.push("approval-requested");
            doc["tui"]["notifications"] = toml_edit::value(notifications);
            let mut text = doc.to_string();
            text.insert_str(
                0,
                "# client-maintained settings\nuser_extra = 'keep-client-edit'\n",
            );
            for i in 0..220 {
                text.push_str(&format!(
                    "\n[projects.'C:\\synthetic\\project-{i:03}']\ntrust_level = 'trusted' # keep project {i}\n"
                ));
            }
            atomic_bytes(&path, text.as_bytes()).unwrap();
            let replaced_id = identity(&path).unwrap();
            assert_ne!(replaced_id, old_id);
            let journal = fs::read(p.journal()).unwrap();
            let before = r32_owned(&p);
            let dry = r32_run(&p, false, force).unwrap();
            assert_eq!(dry.changed.len(), 5);
            assert_eq!(fs::read(p.journal()).unwrap(), journal);
            assert_eq!(r32_owned(&p), before);

            assert_eq!(r32_run(&p, true, force).unwrap().changed.len(), 5);
            let actual = fs::read(&path).unwrap();
            assert_eq!(
                std::str::from_utf8(&actual)
                    .unwrap()
                    .replacen("terminal_title = []\n", "", 1),
                text
            );
            let doc = std::str::from_utf8(&actual)
                .unwrap()
                .parse::<DocumentMut>()
                .unwrap();
            assert_eq!(doc["user_extra"].as_str(), Some("keep-client-edit"));
            assert_eq!(doc["projects"].as_table().unwrap().len(), 220);
            for i in 0..220 {
                assert_eq!(
                    doc["projects"][format!("C:\\synthetic\\project-{i:03}").as_str()]["trust_level"]
                        .as_str(),
                    Some("trusted")
                );
            }
            assert!(doc["tui"]["terminal_title"].as_array().unwrap().is_empty());
            assert_eq!(
                doc["tui"]["notifications"]
                    .as_array()
                    .unwrap()
                    .get(0)
                    .unwrap()
                    .as_str(),
                Some("approval-requested")
            );
            assert_eq!(identity(&held).unwrap(), old_id);
            let m = manifest(&p);
            let e = m.entries.iter().find(|e| e.path == path).unwrap();
            assert_eq!(e.identity, Some(identity(&path).unwrap()));
            assert_eq!(e.hash, hash_bytes(&actual));
            assert_eq!(unprotect(e.payload.as_deref().unwrap()).unwrap(), actual);
            assert!(e.upgrade.is_none());
            let journal = fs::read(p.journal()).unwrap();
            let owned = r32_owned(&p);
            assert!(r32_run(&p, true, force).unwrap().changed.is_empty());
            assert_eq!(fs::read(p.journal()).unwrap(), journal);
            assert_eq!(r32_owned(&p), owned);
            assert_eq!(snapshot(&p), sources);
            super::unwire(&p, true, false).unwrap();
            assert!(!path.exists());
            assert!(!p.journal().exists());
            assert_eq!(identity(&held).unwrap(), old_id);
        }
    }

    #[test]
    fn r92_upgrade_old_r3_default_claude_shape_merges_atomic_config_replace() {
        let (_dir, p) = fixture();
        run(&p, true, Some(CodexMode::Dedicated)).unwrap();
        let path = p.codex_qb_home.join("config.toml");
        let mut doc = fs::read_to_string(&path)
            .unwrap()
            .parse::<DocumentMut>()
            .unwrap();
        doc["tui"]
            .as_table_like_mut()
            .unwrap()
            .remove("terminal_title");
        fs::write(&path, doc.to_string()).unwrap();
        let mut m = manifest(&p);
        let e = m.entries.iter_mut().find(|e| e.path == path).unwrap();
        let bytes = fs::read(&path).unwrap();
        e.hash = hash_bytes(&bytes);
        e.payload = Some(protect(&bytes).unwrap());
        // Earlier R3 used default Claude and omitted the later optional fields.
        let mut old = serde_json::to_value(m).unwrap();
        for field in ["install_completed", "claude_mode", "command"] {
            old.as_object_mut().unwrap().remove(field);
        }
        for e in old["entries"].as_array_mut().unwrap() {
            for field in ["upgrade", "original", "abandoned"] {
                e.as_object_mut().unwrap().remove(field);
            }
        }
        atomic_json(&p.journal(), &old).unwrap();
        assert_eq!(manifest(&p).claude_mode, ClaudeMode::Default);
        let text =
            format!("{doc}\n[projects.'C:\\synthetic\\legacy-r3']\ntrust_level = 'trusted'\n");
        atomic_bytes(&path, text.as_bytes()).unwrap();
        let default_claude = fs::read(&p.claude_settings).unwrap();
        let before = resume_snapshot(&p);
        run(&p, false, Some(CodexMode::Dedicated)).unwrap();
        assert_eq!(resume_snapshot(&p), before);
        run(&p, true, Some(CodexMode::Dedicated)).unwrap();
        let actual = fs::read_to_string(&path).unwrap();
        assert!(actual.contains("terminal_title = []"));
        assert_eq!(actual.replacen("terminal_title = []\n", "", 1), text);
        assert_eq!(fs::read(&p.claude_settings).unwrap(), default_claude);
        super::unwire(&p, true, false).unwrap();
        assert!(!p.journal().exists());
    }

    #[test]
    fn r92_upgrade_current_replaced_config_is_not_adopted_for_unwire() {
        let (_dir, p) = fixture();
        r32_run(&p, true, false).unwrap();
        let path = p.codex_qb_home.join("config.toml");
        let mut text = fs::read_to_string(&path).unwrap();
        text.push_str("\n[projects.'C:\\synthetic\\current']\ntrust_level = 'trusted'\n");
        atomic_bytes(&path, text.as_bytes()).unwrap();
        let id = identity(&path).unwrap();
        let journal = fs::read(p.journal()).unwrap();
        let anchor = serde_json::to_value(
            manifest(&p)
                .entries
                .iter()
                .find(|e| e.path == path)
                .unwrap(),
        )
        .unwrap();
        let qi_config = image_home::path(&p.codex_qb_home)
            .unwrap()
            .join("config.toml");
        for apply in [false, true] {
            assert_eq!(
                r32_run(&p, apply, false).unwrap().changed,
                vec![qi_config.display().to_string()]
            );
            if !apply {
                assert_eq!(fs::read(p.journal()).unwrap(), journal);
            }
            assert_eq!(
                serde_json::to_value(
                    manifest(&p)
                        .entries
                        .iter()
                        .find(|e| e.path == path)
                        .unwrap()
                )
                .unwrap(),
                anchor
            );
            assert_eq!(fs::read(&path).unwrap(), text.as_bytes());
            assert_eq!(identity(&path).unwrap(), id);
        }
        for force in [false, true] {
            assert!(super::unwire(&p, true, force).is_err());
            assert_eq!(fs::read(&path).unwrap(), text.as_bytes());
            assert_eq!(identity(&path).unwrap(), id);
        }
    }

    #[test]
    fn r92_upgrade_pending_config_intent_refuses_later_replacement_even_with_force() {
        let (_dir, p) = fixture();
        r32_old_install(&p);
        let path = p.codex_qb_home.join("config.toml");
        let text = fs::read(&path).unwrap();
        atomic_bytes(&path, &text).unwrap();
        let observed_id = identity(&path).unwrap();
        INTERRUPT.with(|slot| *slot.borrow_mut() = Some((path.clone(), "upgrade-before-scratch")));
        assert!(
            r32_run(&p, true, false)
                .unwrap_err()
                .root_cause()
                .to_string()
                .contains("synthetic creation interruption")
        );
        let m = manifest(&p);
        let e = m.entries.iter().find(|e| e.path == path).unwrap();
        assert_eq!(e.upgrade.as_ref().unwrap().old_identity, observed_id);
        fs::hard_link(&path, path.with_extension("held-intent")).unwrap();
        atomic_bytes(&path, &text).unwrap();
        assert_ne!(identity(&path).unwrap(), observed_id);
        let before = resume_snapshot(&p);
        for force in [false, true] {
            for apply in [false, true] {
                assert!(r32_run(&p, apply, force).is_err());
                assert_eq!(resume_snapshot(&p), before);
            }
            assert!(super::unwire(&p, true, force).is_err());
            assert_eq!(resume_snapshot(&p), before);
        }
    }

    #[test]
    fn r92_upgrade_config_merge_refuses_unsafe_paths_without_mutation() {
        for case in [
            "directory",
            "reparse",
            "parent-reparse",
            "foreign-journal-path",
        ] {
            let (_dir, p) = fixture();
            r32_old_install(&p);
            let path = p.codex_qb_home.join("config.toml");
            let foreign = p.qb_home.join("foreign");
            fs::create_dir(&foreign).unwrap();
            let marker = foreign.join("marker");
            fs::write(&marker, "preserve foreign content").unwrap();
            match case {
                "directory" | "reparse" => {
                    fs::remove_file(&path).unwrap();
                    fs::create_dir(&path).unwrap();
                    if case == "reparse" {
                        junction(&path, &foreign).unwrap();
                    }
                }
                "parent-reparse" => {
                    fs::rename(&p.codex_qb_home, p.qb_home.join("held-home")).unwrap();
                    fs::create_dir(&p.codex_qb_home).unwrap();
                    junction(&p.codex_qb_home, &foreign).unwrap();
                }
                "foreign-journal-path" => {
                    let mut m = manifest(&p);
                    m.entries.iter_mut().find(|e| e.path == path).unwrap().path = marker.clone();
                    atomic_json(&p.journal(), &m).unwrap();
                }
                _ => unreachable!(),
            }
            let before = resume_snapshot(&p);
            for force in [false, true] {
                for apply in [false, true] {
                    assert!(r32_run(&p, apply, force).is_err(), "{case}");
                    assert_eq!(resume_snapshot(&p), before, "{case}");
                    assert_eq!(
                        fs::read_to_string(&marker).unwrap(),
                        "preserve foreign content"
                    );
                }
            }
        }
    }

    #[test]
    fn r32_upgrade_interruptions_resume_and_unwire_exact_owned_objects() {
        for stage in [
            "upgrade-before-scratch",
            "after-create",
            "upgrade-after-identity",
            "upgrade-after-write",
            "upgrade-after-replace",
            "upgrade-before-final-journal",
        ] {
            for reverse in [false, true] {
                let (_dir, p) = fixture();
                r32_old_install(&p);
                let path = p.codex_qb_home.join("config.toml");
                let unrelated = p.codex_qb_home.join("unrelated.txt");
                fs::write(&unrelated, "preserve unknown data").unwrap();
                INTERRUPT.with(|slot| *slot.borrow_mut() = Some((path.clone(), stage)));
                assert!(
                    r32_run(&p, true, false)
                        .unwrap_err()
                        .root_cause()
                        .to_string()
                        .contains("synthetic creation interruption")
                );
                let m = manifest(&p);
                let e = m.entries.iter().find(|e| e.path == path).unwrap();
                assert!(e.upgrade.is_some());
                let published = identity(&path).unwrap();
                if reverse {
                    super::unwire(&p, true, false).unwrap();
                    assert!(!path.exists());
                } else {
                    r32_run(&p, true, false).unwrap();
                    if stage == "upgrade-after-replace" || stage == "upgrade-before-final-journal" {
                        assert_eq!(identity(&path).unwrap(), published);
                    }
                    assert!(manifest(&p).entries.iter().all(|e| e.upgrade.is_none()));
                    super::unwire(&p, true, false).unwrap();
                }
                assert_eq!(
                    fs::read_to_string(&unrelated).unwrap(),
                    "preserve unknown data"
                );
            }
        }
    }

    #[test]
    fn r32_upgrade_unwire_refuses_substituted_new_object_even_with_force() {
        let (_dir, p) = fixture();
        r32_old_install(&p);
        let path = p.codex_qb_home.join("config.toml");
        INTERRUPT.with(|slot| *slot.borrow_mut() = Some((path.clone(), "upgrade-after-replace")));
        assert!(r32_run(&p, true, false).is_err());
        let bytes = fs::read(&path).unwrap();
        fs::rename(&path, path.with_extension("held-staged-new")).unwrap();
        fs::write(&path, &bytes).unwrap();
        let journal = fs::read(p.journal()).unwrap();
        assert!(super::unwire(&p, true, true).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(fs::read(p.journal()).unwrap(), journal);
        assert!(p.npm_dir.join("claude-qb.cmd").exists());
    }

    #[test]
    fn r32_upgrade_mixed_modes_keep_real_original_backup_anchor() {
        let (_dir, p) = fixture();
        fs::write(
            &p.codex_auth,
            r#"{"auth_mode":"apikey","OPENAI_API_KEY":"synthetic-old"}"#,
        )
        .unwrap();
        let original_sources = snapshot(&p);
        claude_run(&p, true, CodexMode::Default, Some(ClaudeMode::Dedicated)).unwrap();
        let launcher_path = p.npm_dir.join("claude-qb.cmd");
        fs::write(&launcher_path, "@echo off\r\nrem old R3 synthetic\r\n").unwrap();
        let mut m = manifest(&p);
        let e = m
            .entries
            .iter_mut()
            .find(|e| e.path == launcher_path)
            .unwrap();
        e.hash = hash_file(&launcher_path).unwrap();
        e.payload = Some(protect(&fs::read(&launcher_path).unwrap()).unwrap());
        atomic_json(&p.journal(), &m).unwrap();
        let anchors = m
            .entries
            .iter()
            .filter(|e| e.original.is_some())
            .map(|e| (e.path.clone(), serde_json::to_value(e).unwrap()))
            .collect::<Vec<_>>();
        assert!(!anchors.is_empty());
        claude_run(&p, true, CodexMode::Default, Some(ClaudeMode::Dedicated)).unwrap();
        let upgraded = manifest(&p);
        for (path, value) in anchors {
            assert_eq!(
                serde_json::to_value(upgraded.entries.iter().find(|e| e.path == path).unwrap())
                    .unwrap(),
                value
            );
        }
        super::unwire(&p, true, false).unwrap();
        assert_eq!(snapshot(&p), original_sources);
    }

    #[test]
    fn r32_upgrade_leaves_already_current_config_and_settings_identity_unchanged() {
        let (_dir, p) = fixture();
        r32_old_install(&p);
        r32_run(&p, true, false).unwrap();
        let prior = r32_owned(&p);
        let path = p.npm_dir.join("codex-qb.cmd");
        fs::write(&path, "@echo off\r\nrem old synthetic launcher\r\n").unwrap();
        let mut m = manifest(&p);
        let e = m.entries.iter_mut().find(|e| e.path == path).unwrap();
        e.hash = hash_file(&path).unwrap();
        e.payload = Some(protect(&fs::read(&path).unwrap()).unwrap());
        atomic_json(&p.journal(), &m).unwrap();
        assert_eq!(
            r32_run(&p, true, false).unwrap().changed,
            vec![path.display().to_string()]
        );
        for (name, bytes, id) in prior {
            if name != path {
                assert_eq!(fs::read(&name).unwrap(), bytes);
                assert_eq!(identity(&name).unwrap(), id);
            }
        }
    }

    #[test]
    fn r32_upgrade_legacy_partial_install_keeps_resume_path() {
        let (_dir, p) = fixture();
        let path = p.codex_qb_home.join("config.toml");
        INTERRUPT.with(|slot| *slot.borrow_mut() = Some((path.clone(), "after-publish")));
        assert!(claude_run(&p, true, CodexMode::Dedicated, Some(ClaudeMode::Dedicated)).is_err());
        let mut old = serde_json::to_value(manifest(&p)).unwrap();
        old.as_object_mut().unwrap().remove("install_completed");
        atomic_json(&p.journal(), &old).unwrap();
        assert!(!completed_install(&manifest(&p)).unwrap());
        r32_run(&p, true, false).unwrap();
        assert_eq!(manifest(&p).install_completed, Some(true));
        assert!(
            manifest(&p)
                .entries
                .iter()
                .all(|e| e.done && e.upgrade.is_none())
        );
        super::unwire(&p, true, false).unwrap();
    }

    #[test]
    fn r32_upgrade_rejects_missing_key_and_saved_payload_hash_changes_before_mutation() {
        for target in [
            "missing-key",
            "config.toml",
            "settings.json",
            "codex-qb.cmd",
        ] {
            let (_dir, p) = fixture();
            r32_old_install(&p);
            if target == "missing-key" {
                fs::remove_file(&p.client_key).unwrap();
            } else {
                let mut m = manifest(&p);
                let e = m
                    .entries
                    .iter_mut()
                    .find(|e| e.path.file_name().is_some_and(|name| name == target))
                    .unwrap();
                let mut bytes = unprotect(e.payload.as_deref().unwrap()).unwrap();
                // Keep parsed key/port values unchanged: the digest must reject.
                bytes.push(b'\n');
                e.payload = Some(protect(&bytes).unwrap());
                atomic_json(&p.journal(), &m).unwrap();
            }
            let before = resume_snapshot(&p);
            assert!(r32_run(&p, true, true).is_err());
            assert_eq!(resume_snapshot(&p), before);
        }
    }

    #[test]
    fn r32_upgrade_force_refuses_current_connection_drift_without_mutation() {
        for field in [
            "openai_base_url",
            "ANTHROPIC_BASE_URL",
            "ANTHROPIC_AUTH_TOKEN",
        ] {
            let (_dir, p) = fixture();
            r32_old_install(&p);
            let path = if field == "openai_base_url" {
                p.codex_qb_home.join("config.toml")
            } else {
                claude_home(&p).unwrap().join("settings.json")
            };
            let id = identity(&path).unwrap();
            if field == "openai_base_url" {
                let mut doc = fs::read_to_string(&path)
                    .unwrap()
                    .parse::<DocumentMut>()
                    .unwrap();
                doc[field] = toml_edit::value("http://127.0.0.1:10291/v1");
                fs::write(&path, doc.to_string()).unwrap();
            } else {
                let mut value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                value["env"][field] = serde_json::json!(if field == "ANTHROPIC_AUTH_TOKEN" {
                    "synthetic-edited-token"
                } else {
                    "http://127.0.0.1:10291"
                });
                fs::write(&path, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
            }
            assert_eq!(identity(&path).unwrap(), id);
            // A proven legacy cleanup must also wait until all connection checks pass.
            let mut m = manifest(&p);
            let e = m
                .entries
                .iter_mut()
                .find(|e| e.path == p.npm_dir.join("codex-qb.cmd"))
                .unwrap();
            let scratch = pending_path(e);
            fs::hard_link(&e.path, &scratch).unwrap();
            e.pending_identity = Some(identity(&scratch).unwrap());
            atomic_json(&p.journal(), &m).unwrap();
            let before = resume_snapshot(&p);
            let owned = r32_owned(&p);
            let journal = fs::read(p.journal()).unwrap();
            let edited = fs::read(&path).unwrap();
            for apply in [false, true] {
                let error = r32_run(&p, apply, true).unwrap_err();
                assert!(
                    error
                        .root_cause()
                        .to_string()
                        .contains("기존 연결의 포트/키")
                );
                assert_eq!(fs::read(&path).unwrap(), edited);
                assert_eq!(fs::read(p.journal()).unwrap(), journal);
                assert_eq!(resume_snapshot(&p), before);
                assert_eq!(r32_owned(&p), owned);
                assert!(scratch.exists());
            }
        }
    }

    #[test]
    fn r32_upgrade_legacy_publication_scratch_requires_exact_proof_before_any_mutation() {
        for control in ["owned", "substituted", "unproven"] {
            let (_dir, p) = fixture();
            r32_old_install(&p);
            let sources = snapshot(&p);
            let mut m = manifest(&p);
            assert!(m.install_completed.is_none());
            let e = m
                .entries
                .iter_mut()
                .find(|e| e.path == p.npm_dir.join("codex-qb.cmd"))
                .unwrap();
            let scratch = pending_path(e);
            fs::hard_link(&e.path, &scratch).unwrap();
            let id = identity(&scratch).unwrap();
            e.pending_identity = Some(id.clone());
            let bytes = fs::read(&scratch).unwrap();
            if control == "substituted" {
                fs::remove_file(&scratch).unwrap();
                fs::write(&scratch, &bytes).unwrap();
                assert_ne!(identity(&scratch).unwrap(), id); // final link keeps ID alive
            } else if control == "unproven" {
                e.pending_identity = None;
            }
            atomic_json(&p.journal(), &m).unwrap();
            let unknown = p.npm_dir.join("unknown-sibling.txt");
            fs::write(&unknown, "keep unknown").unwrap();
            let before = resume_snapshot(&p);
            let journal = fs::read(p.journal()).unwrap();
            if control == "owned" {
                r32_run(&p, false, false).unwrap();
                assert_eq!(resume_snapshot(&p), before);
                assert_eq!(fs::read(p.journal()).unwrap(), journal);
                r32_run(&p, true, false).unwrap();
                assert!(!scratch.exists());
                assert!(r32_run(&p, true, false).unwrap().changed.is_empty());
                super::unwire(&p, true, false).unwrap();
            } else {
                for apply in [false, true] {
                    assert!(r32_run(&p, apply, true).is_err());
                    assert_eq!(resume_snapshot(&p), before);
                    assert_eq!(fs::read(p.journal()).unwrap(), journal);
                    assert_eq!(fs::read(&scratch).unwrap(), bytes);
                }
            }
            assert_eq!(fs::read_to_string(unknown).unwrap(), "keep unknown");
            assert_eq!(snapshot(&p), sources);
        }
    }

    #[test]
    fn r32_upgrade_recorded_optional_actions_and_default_session_entries_are_not_replayed() {
        struct ResetOptionalMutations;
        impl Drop for ResetOptionalMutations {
            fn drop(&mut self) {
                OPTIONAL_MUTATIONS.with(|slot| *slot.borrow_mut() = None);
            }
        }
        for legacy in [false, true] {
            for stage in [
                None,
                Some("upgrade-before-scratch"),
                Some("upgrade-after-replace"),
            ] {
                let (dir, mut p) = fixture();
                fs::write(
                    &p.codex_auth,
                    r#"{"auth_mode":"apikey","OPENAI_API_KEY":"synthetic-old"}"#,
                )
                .unwrap();
                let session = dir.path().join("default-session");
                let chatgpt = dir.path().join("chatgpt-session");
                fs::create_dir(&session).unwrap();
                fs::create_dir(&chatgpt).unwrap();
                let auth = session.join("auth.json");
                fs::write(
                    &auth,
                    r#"{"auth_mode":"apikey","OPENAI_API_KEY":"synthetic-session-old"}"#,
                )
                .unwrap();
                fs::write(chatgpt.join("auth.json"), r#"{"auth_mode":"chatgpt"}"#).unwrap();
                let map = dir.path().join("session-homes.json");
                let value = serde_json::json!({"sessions":{"api":session,"chatgpt":chatgpt}});
                fs::write(&map, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
                p.codex_session_homes = session_homes_from_value(&value, dir.path());
                p.codex_session_auth.push(auth.clone());
                p.session_homes_file = Some(map.clone());
                let mut options = claude_options(CodexMode::Default, Some(ClaudeMode::Dedicated));
                options.detach_chatgpt_session_homes = true;
                wire_with_task_query(&p, true, options, &|_| panic!("unrequested task query"))
                    .unwrap();
                let mut m = manifest(&p);
                let path = p.npm_dir.join("claude-qb.cmd");
                fs::write(&path, "@echo off\r\nrem old synthetic wrapper\r\n").unwrap();
                let e = m.entries.iter_mut().find(|e| e.path == path).unwrap();
                e.hash = hash_file(&path).unwrap();
                e.payload = Some(protect(&fs::read(&path).unwrap()).unwrap());
                if legacy {
                    // Include the final done-write / publication-cleanup gap.
                    let scratch = pending_path(e);
                    fs::hard_link(&path, &scratch).unwrap();
                    e.pending_identity = Some(identity(&scratch).unwrap());
                    m.install_completed = None;
                }
                m.autostart = Some(OptionalActionJournal {
                    before: Original {
                        present: false,
                        value: None,
                    },
                    before_type: 1,
                    after: "synthetic-recorded-autostart".into(),
                    after_type: 1,
                });
                m.tasks = vec![TaskJournal {
                    name: "cliproxyapi-proxy".into(),
                    was_enabled: true,
                    after_enabled: false,
                }];
                atomic_json(&p.journal(), &m).unwrap();
                let initial = OptionalMutationState {
                    autostart: "synthetic-current-autostart".into(),
                    tasks: [("cliproxyapi-proxy".into(), true)].into_iter().collect(),
                    calls: 0,
                };
                let _reset = ResetOptionalMutations;
                OPTIONAL_MUTATIONS.with(|slot| *slot.borrow_mut() = Some(initial.clone()));
                // Positive control proves these recorded actions hit the fake mutation backend.
                set_autostart(m.autostart.as_ref().unwrap()).unwrap();
                disable_cpa_tasks(&m.tasks).unwrap();
                OPTIONAL_MUTATIONS.with(|slot| {
                    let state = slot.borrow();
                    let state = state.as_ref().unwrap();
                    assert_eq!(state.calls, 2);
                    assert_eq!(state.autostart, "synthetic-recorded-autostart");
                    assert!(!state.tasks["cliproxyapi-proxy"]);
                });
                OPTIONAL_MUTATIONS.with(|slot| *slot.borrow_mut() = Some(initial.clone()));
                let defaults = m
                    .entries
                    .iter()
                    .filter(|e| e.original.is_some())
                    .map(|e| {
                        (
                            e.path.clone(),
                            serde_json::to_value(e).unwrap(),
                            fs::read(&e.path).unwrap(),
                            identity(&e.path).unwrap(),
                        )
                    })
                    .collect::<Vec<_>>();
                assert!(defaults.iter().any(|e| e.0 == auth));
                assert!(defaults.iter().any(|e| e.0 == map));
                claude_run(&p, false, CodexMode::Default, Some(ClaudeMode::Dedicated)).unwrap();
                if let Some(stage) = stage {
                    INTERRUPT.with(|slot| *slot.borrow_mut() = Some((path.clone(), stage)));
                    assert!(
                        claude_run(&p, true, CodexMode::Default, Some(ClaudeMode::Dedicated))
                            .is_err()
                    );
                    OPTIONAL_MUTATIONS
                        .with(|slot| assert_eq!(slot.borrow().as_ref(), Some(&initial)));
                }
                claude_run(&p, true, CodexMode::Default, Some(ClaudeMode::Dedicated)).unwrap();
                assert!(
                    claude_run(&p, true, CodexMode::Default, Some(ClaudeMode::Dedicated))
                        .unwrap()
                        .changed
                        .is_empty()
                );
                OPTIONAL_MUTATIONS.with(|slot| assert_eq!(slot.borrow().as_ref(), Some(&initial)));
                let after = manifest(&p);
                assert_eq!(
                    serde_json::to_value(&m.autostart).unwrap(),
                    serde_json::to_value(&after.autostart).unwrap()
                );
                assert_eq!(
                    serde_json::to_value(&m.tasks).unwrap(),
                    serde_json::to_value(&after.tasks).unwrap()
                );
                for (path, entry, bytes, id) in defaults {
                    assert_eq!(
                        serde_json::to_value(
                            after.entries.iter().find(|e| e.path == path).unwrap()
                        )
                        .unwrap(),
                        entry
                    );
                    assert_eq!(fs::read(&path).unwrap(), bytes);
                    assert_eq!(identity(&path).unwrap(), id);
                }
            }
        }
    }

    fn ttl_run(
        p: &CutoverPaths,
        apply: bool,
        ttl: Option<MainCacheTtl>,
        force: bool,
    ) -> Result<Report> {
        let options = WireOptions {
            codex_mode: Some(CodexMode::None),
            claude_mode: None,
            claude_main_cache_ttl: ttl,
            force,
            ..WireOptions::default()
        };
        wire_with_task_query(p, apply, options, &|_| panic!("unrequested task backend"))
    }
    /// The saved decision as every reader sees it (side file first).
    fn decision(p: &CutoverPaths) -> Option<MainCacheTtl> {
        saved_decision(&p.journal(), &load_manifest(p).unwrap()).unwrap()
    }
    fn user_of(p: &CutoverPaths) -> PathBuf {
        claude_home(p).unwrap().parent().unwrap().to_path_buf()
    }
    fn dedicated_settings(p: &CutoverPaths) -> PathBuf {
        claude_home(p).unwrap().join("settings.json")
    }
    /// Every Claude-side file a decision change must leave alone (I1, A9).
    fn claude_files(p: &CutoverPaths) -> Vec<Option<Vec<u8>>> {
        [
            p.claude_settings.clone(),
            dedicated_settings(p),
            p.npm_dir.join("claude-qb.cmd"),
        ]
        .iter()
        .map(|path| fs::read(path).ok())
        .collect()
    }

    #[test]
    fn r5_a4_fresh_install_decides_1h_and_writes_pre_r5_bytes() {
        let (_dir, p) = fixture();
        let preview = ttl_run(&p, false, None, false).unwrap();
        assert!(output(&preview).contains("주 대화 캐시 수명 결정: 새 설치 → 1h"));
        assert!(output(&preview).contains("현재 폴더에서 claude-qb를 실행하면: "));
        assert!(!p.journal().exists());
        ttl_run(&p, true, None, false).unwrap();
        assert_eq!(decision(&p), Some(MainCacheTtl::OneHour));
        let expected = serde_json::json!({"env":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:10200","ANTHROPIC_AUTH_TOKEN":KEY,"CLAUDE_CODE_DISABLE_TERMINAL_TITLE":"1"}});
        assert_eq!(
            fs::read(dedicated_settings(&p)).unwrap(),
            serde_json::to_vec(&expected).unwrap()
        );
        for path in [dedicated_settings(&p), p.npm_dir.join("claude-qb.cmd")] {
            let text = fs::read_to_string(path).unwrap();
            for key in [
                "promptCacheTtl",
                "subagentPromptCacheTtl",
                "idleCompaction",
                "PROMPT_CACHE",
            ] {
                assert!(!text.contains(key));
            }
        }
        assert_eq!(
            launch_cache_ttl(&p.qb_home, Some(&dedicated_settings(&p))),
            Wiring::Decided(Some(MainCacheTtl::OneHour))
        );
        let (_dir, p) = fixture();
        ttl_run(&p, true, Some(MainCacheTtl::Default), false).unwrap();
        assert_eq!(decision(&p), Some(MainCacheTtl::Default));
    }

    /// Simulate a legacy reader that shares read access only.
    fn legacy_lease(p: &CutoverPaths) -> fs::File {
        use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;
        OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ.0)
            .open(p.journal())
            .unwrap()
    }

    fn ttl_only(p: &CutoverPaths, apply: bool, ttl: MainCacheTtl) -> Result<Report> {
        let options = WireOptions {
            claude_main_cache_ttl: Some(ttl),
            ..WireOptions::default()
        };
        wire_with_task_query(p, apply, options, &|_| {
            panic!("decision change queried tasks")
        })
    }

    /// Complete Codex+Claude dedicated install with a schema-3 journal.
    fn leased_install() -> (tempfile::TempDir, CutoverPaths) {
        let (dir, p) = fixture();
        r32_run(&p, true, false).unwrap();
        assert_eq!(load_manifest(&p).unwrap().schema, 3);
        (dir, p)
    }

    #[test]
    fn r5_cache_only_preserves_other_files_and_obeys_preview() {
        let (_dir, p) = leased_install();
        let _lease = legacy_lease(&p);
        let journal = fs::read(p.journal()).unwrap();
        let before = claude_files(&p);
        cache_only(&p, false, MainCacheTtl::Default).unwrap();
        assert!(!decision_path(&p.journal()).exists());
        cache_only(&p, true, MainCacheTtl::Default).unwrap();
        assert_eq!(decision(&p), Some(MainCacheTtl::Default));
        assert_eq!(claude_files(&p), before);
        assert_eq!(fs::read(p.journal()).unwrap(), journal);
    }

    #[test]
    fn r5_side_file_changes_the_decision_while_the_journal_is_leased() {
        let (_dir, p) = leased_install();
        let side = decision_path(&p.journal());
        assert!(!side.exists());
        let settings = dedicated_settings(&p);
        let journal = fs::read(p.journal()).unwrap();
        let lease = legacy_lease(&p);
        // The lease blocks every journal rewrite, while allowing reads.
        let error = save_manifest(&p, &load_manifest(&p).unwrap()).unwrap_err();
        assert_eq!(error.to_string(), JOURNAL_LEASED);

        for (ttl, label) in [
            (MainCacheTtl::Default, "1h → default (저장함)"),
            (MainCacheTtl::OneHour, "default → 1h (저장함)"),
        ] {
            let report = ttl_only(&p, true, ttl).unwrap();
            assert!(output(&report).contains(label), "{report:?}");
            assert_eq!(fs::read(p.journal()).unwrap(), journal);
            let saved: Value = serde_json::from_slice(&fs::read(&side).unwrap()).unwrap();
            assert_eq!(saved["schema"], 1);
            assert_eq!(
                saved["claude_main_cache_ttl"],
                serde_json::to_value(ttl).unwrap()
            );
            // Launcher and doctor read the same view (doctor_line calls it).
            assert_eq!(
                launch_cache_ttl(&p.qb_home, Some(&settings)),
                Wiring::Decided(Some(ttl))
            );
            assert_eq!(journal_wiring(&p.journal()), Wiring::Decided(Some(ttl)));
        }
        let preview = ttl_only(&p, false, MainCacheTtl::OneHour).unwrap();
        let text = output(&preview);
        assert!(
            text.contains("주 대화 캐시 수명 결정: 1h (그대로)"),
            "{text}"
        );
        assert!(
            text.contains("현재 폴더에서 claude-qb를 실행하면:"),
            "{text}"
        );
        assert_eq!(fs::read(p.journal()).unwrap(), journal);

        // An unreadable side file never falls back to the journal value.
        let good = fs::read(&side).unwrap();
        fs::write(&side, b"{").unwrap();
        assert_eq!(
            launch_cache_ttl(&p.qb_home, Some(&settings)),
            Wiring::Unavailable(DECISION_UNREADABLE)
        );
        fs::write(&side, good).unwrap();

        drop(lease);
        super::unwire(&p, true, false).unwrap();
        assert!(!side.exists() && !p.journal().exists());
    }

    #[test]
    fn r5_side_file_wins_and_a_stale_one_never_reaches_a_new_install() {
        let (_dir, p) = leased_install();
        let side = decision_path(&p.journal());
        // Journal field 1h (fresh install), side file default: the side file wins.
        save_decision(&p.journal(), MainCacheTtl::Default).unwrap();
        assert_eq!(decision(&p), Some(MainCacheTtl::Default));
        // A side file left behind (interrupted unwire) is removed by the next
        // install, whose journal records its own decision.
        let journal = fs::read(p.journal()).unwrap();
        let held = p.journal().with_extension("held");
        fs::rename(p.journal(), &held).unwrap();
        assert!(side.exists());
        let preview = ttl_only(&p, false, MainCacheTtl::OneHour);
        drop(preview);
        assert!(side.exists(), "a preview removes nothing");
        fs::rename(&held, p.journal()).unwrap();
        assert_eq!(fs::read(p.journal()).unwrap(), journal);
        super::unwire(&p, true, false).unwrap();
        assert!(!side.exists());
        save_decision(&p.journal(), MainCacheTtl::Default).unwrap();
        r32_run(&p, true, false).unwrap();
        assert!(!side.exists());
        assert_eq!(decision(&p), Some(MainCacheTtl::OneHour));
    }

    #[test]
    fn r5_fresh_and_retained_wire_preserve_side_file_until_validated_plan() {
        for retained in [false, true] {
            let (_dir, p) = fixture();
            if retained {
                r32_run(&p, true, false).unwrap();
                let sessions = p.codex_qb_home.join("sessions");
                fs::create_dir_all(&sessions).unwrap();
                fs::write(sessions.join("keep.jsonl"), "synthetic session").unwrap();
                super::unwire(&p, true, false).unwrap();
                assert!(manifest(&p).retained);
            }
            save_decision(&p.journal(), MainCacheTtl::Default).unwrap();
            let side = decision_path(&p.journal());
            let bytes = fs::read(&side).unwrap();
            let journal = fs::read(p.journal()).ok();

            // An early preflight failure must leave even a stale side file alone.
            fs::remove_file(&p.client_key).unwrap();
            assert!(r32_run(&p, true, false).is_err());
            assert_eq!(fs::read(&side).unwrap(), bytes);
            assert_eq!(fs::read(p.journal()).ok(), journal);
            fs::write(&p.client_key, KEY).unwrap();

            r32_run(&p, true, false).unwrap();
            assert!(!side.exists());
            assert_eq!(decision(&p), Some(MainCacheTtl::OneHour));
        }
    }

    #[test]
    fn r5_fresh_and_retained_wire_refuse_redirected_decision_ancestor() {
        for retained in [false, true] {
            let (dir, p) = fixture();
            if retained {
                r32_run(&p, true, false).unwrap();
                let sessions = p.codex_qb_home.join("sessions");
                fs::create_dir_all(&sessions).unwrap();
                fs::write(sessions.join("keep.jsonl"), "synthetic session").unwrap();
                super::unwire(&p, true, false).unwrap();
                assert!(manifest(&p).retained);
            }
            let journal = p.journal();
            let parent = journal.parent().unwrap();
            let foreign = dir.path().join("foreign-journal");
            if retained {
                fs::rename(parent, &foreign).unwrap();
            } else {
                fs::create_dir(&foreign).unwrap();
            }
            let unrelated = foreign.join(DECISION_FILE);
            fs::write(&unrelated, "unrelated user data").unwrap();
            fs::create_dir(parent).unwrap();
            junction(parent, &foreign).unwrap();

            let result = r32_run(&p, true, false);
            let actual = fs::read(&unrelated);
            fs::remove_dir(parent).unwrap();
            assert!(result.is_err());
            assert_eq!(actual.unwrap(), b"unrelated user data");
        }
    }

    #[test]
    fn r5_leased_upgrade_preserves_publication_and_pending_replacement() {
        for staged in [false, true] {
            let (_dir, p) = fixture();
            r32_old_install(&p);
            let scratch = if staged {
                let path = p.codex_qb_home.join("config.toml");
                INTERRUPT.with(|slot| {
                    *slot.borrow_mut() = Some((path.clone(), "upgrade-after-identity"))
                });
                assert!(r32_run(&p, true, false).is_err());
                let m = manifest(&p);
                let e = m.entries.iter().find(|e| e.path == path).unwrap();
                assert!(e.upgrade.is_some() && e.pending_identity.is_some());
                pending_path(e)
            } else {
                let mut m = manifest(&p);
                let e = m
                    .entries
                    .iter_mut()
                    .find(|e| e.path == p.npm_dir.join("codex-qb.cmd"))
                    .unwrap();
                let scratch = pending_path(e);
                fs::hard_link(&e.path, &scratch).unwrap();
                e.pending_identity = Some(identity(&scratch).unwrap());
                atomic_json(&p.journal(), &m).unwrap();
                scratch
            };
            let before = resume_snapshot(&p);
            let bytes = fs::read(&scratch).unwrap();
            let lease = legacy_lease(&p);
            let error = r32_run(&p, true, false).unwrap_err();
            assert!(
                error.chain().any(|c| c.to_string() == JOURNAL_LEASED),
                "{error:#}"
            );
            assert_eq!(resume_snapshot(&p), before);
            assert_eq!(fs::read(&scratch).unwrap(), bytes);
            drop(lease);
            r32_run(&p, true, false).unwrap();
            assert!(!scratch.exists());
        }
    }

    #[test]
    fn r5_journal_rewrites_under_the_lease_refuse_with_the_fixed_message_and_change_nothing() {
        let (_dir, p) = leased_install();
        // A wire upgrade that must rewrite the journal: an older owned launcher.
        let path = p.npm_dir.join("codex-qb.cmd");
        let old_bytes = r81_old_r32_codex_launcher();
        fs::write(&path, &old_bytes).unwrap();
        let mut m = manifest(&p);
        let entry = m.entries.iter_mut().find(|e| e.path == path).unwrap();
        entry.hash = hash_bytes(&old_bytes);
        entry.payload = Some(protect(&old_bytes).unwrap());
        entry.identity = Some(identity(&path).unwrap());
        atomic_json(&p.journal(), &m).unwrap();
        save_decision(&p.journal(), MainCacheTtl::Default).unwrap();
        let side = fs::read(decision_path(&p.journal())).unwrap();
        let journal = fs::read(p.journal()).unwrap();
        let owned = r32_owned(&p);
        let lease = legacy_lease(&p);

        let refusals = [
            ("wire upgrade", r32_run(&p, true, false).map(|_| ())),
            ("unwire", super::unwire(&p, true, false).map(|_| ())),
        ];
        for (case, result) in refusals {
            let error = result.unwrap_err();
            assert!(
                error.chain().any(|c| c.to_string() == JOURNAL_LEASED),
                "{case}: {error:#}"
            );
            assert_eq!(
                crate::platform::friendly_error(&error).as_deref(),
                Some(JOURNAL_LEASED),
                "{case}"
            );
            assert_eq!(fs::read(p.journal()).unwrap(), journal, "{case}");
            assert_eq!(r32_owned(&p), owned, "{case}");
            assert_eq!(
                fs::read(decision_path(&p.journal())).unwrap(),
                side,
                "{case}"
            );
        }
        assert_eq!(fs::read(&path).unwrap(), old_bytes);
        // Previews never need the journal and still work.
        assert!(r32_run(&p, false, false).is_ok());
        drop(lease);
        assert!(r32_run(&p, true, false).is_ok());
        assert_ne!(fs::read(&path).unwrap(), old_bytes);
    }

    #[test]
    fn r5_a8_a9_a11_only_the_explicit_option_changes_the_decision() {
        let (_dir, p) = fixture();
        ttl_run(&p, true, None, false).unwrap();
        let files = claude_files(&p);
        // Preview shows old and new, and changes nothing.
        let preview = ttl_run(&p, false, Some(MainCacheTtl::Default), false).unwrap();
        assert!(output(&preview).contains("주 대화 캐시 수명 결정: 1h → default"));
        assert_eq!(decision(&p), Some(MainCacheTtl::OneHour));
        let report = ttl_run(&p, true, Some(MainCacheTtl::Default), false).unwrap();
        assert!(output(&report).contains("1h → default (저장함)"));
        assert_eq!(decision(&p), Some(MainCacheTtl::Default));
        // Refresh and --force keep it; each command twice leaves the journal bytes.
        for force in [false, true] {
            ttl_run(&p, true, None, force).unwrap();
            assert_eq!(decision(&p), Some(MainCacheTtl::Default));
        }
        for ttl in [Some(MainCacheTtl::Default), None] {
            ttl_run(&p, true, ttl, false).unwrap();
            let bytes = fs::read(p.journal()).unwrap();
            let again = ttl_run(&p, true, ttl, false).unwrap();
            assert!(output(&again).contains("default (그대로)"));
            assert_eq!(bytes, fs::read(p.journal()).unwrap(), "A11 {ttl:?}");
        }
        assert_eq!(
            launch_cache_ttl(&p.qb_home, Some(&dedicated_settings(&p))),
            Wiring::Decided(Some(MainCacheTtl::Default))
        );
        // A pre-R5 journal (no field, no side file) stays undecided until the
        // explicit option.
        let mut m = load_manifest(&p).unwrap();
        m.claude_main_cache_ttl = None;
        save_manifest(&p, &m).unwrap();
        remove_decision(&p.journal()).unwrap();
        assert!(
            !fs::read_to_string(p.journal())
                .unwrap()
                .contains("claude_main_cache_ttl")
        );
        for force in [false, true] {
            let report = ttl_run(&p, true, None, force).unwrap();
            assert!(output(&report).contains("없음(R5 이전 설치, default와 같음) (그대로)"));
            assert_eq!(decision(&p), None);
        }
        ttl_run(&p, true, Some(MainCacheTtl::OneHour), false).unwrap();
        assert_eq!(decision(&p), Some(MainCacheTtl::OneHour));
        // A9: no setting file changed through all of the above.
        assert_eq!(files, claude_files(&p));
    }

    #[test]
    fn r5_a10_interrupted_decision_saves_are_old_or_new_and_survive_refused_refresh() {
        for target in [MainCacheTtl::Default, MainCacheTtl::OneHour] {
            for (stage, kept) in [
                ("decision-before-save", false),
                ("decision-after-save", true),
            ] {
                let (_dir, p) = fixture();
                ttl_run(&p, true, None, false).unwrap();
                if target == MainCacheTtl::OneHour {
                    ttl_run(&p, true, Some(MainCacheTtl::Default), false).unwrap();
                }
                let before = decision(&p);
                INTERRUPT.with(|s| *s.borrow_mut() = Some((p.journal(), stage)));
                assert!(ttl_run(&p, true, Some(target), false).is_err());
                let now = decision(&p);
                assert_eq!(now, if kept { Some(target) } else { before }, "{stage}");
                let expected = match now {
                    Some(MainCacheTtl::OneHour) => Wiring::Decided(Some(MainCacheTtl::OneHour)),
                    other => Wiring::Decided(other),
                };
                assert_eq!(
                    launch_cache_ttl(&p.qb_home, Some(&dedicated_settings(&p))),
                    expected
                );
            }
        }
        // A hand-edited dedicated settings file refuses the file refresh, but the
        // decision change is saved first and stays.
        let (_dir, p) = fixture();
        ttl_run(&p, true, None, false).unwrap();
        fs::write(dedicated_settings(&p), br#"{"promptCacheTtl":"5m"}"#).unwrap();
        let refused = ttl_run(&p, true, Some(MainCacheTtl::Default), false);
        let error = refused.unwrap_err().to_string();
        assert!(error.contains("upgrade-file-preflight"), "{error}");
        assert!(!error.contains("5m"));
        assert_eq!(decision(&p), Some(MainCacheTtl::Default));
        assert_eq!(
            fs::read(dedicated_settings(&p)).unwrap(),
            br#"{"promptCacheTtl":"5m"}"#
        );
    }

    #[test]
    fn r5_a12_a13_unwire_cleans_up_and_other_wirings_refuse_the_option() {
        let (_dir, p) = fixture();
        let claude_before = fs::read(&p.claude_settings).unwrap();
        ttl_run(&p, true, Some(MainCacheTtl::Default), false).unwrap();
        unwire(&p, true, false).unwrap();
        assert!(!p.journal().exists());
        assert!(!claude_home(&p).unwrap().exists());
        assert!(!p.npm_dir.join("claude-qb.cmd").exists());
        assert_eq!(claude_before, fs::read(&p.claude_settings).unwrap());
        for mode in [ClaudeMode::Default, ClaudeMode::None] {
            for apply in [false, true] {
                let options = WireOptions {
                    codex_mode: Some(CodexMode::Dedicated),
                    claude_mode: Some(mode),
                    claude_main_cache_ttl: Some(MainCacheTtl::OneHour),
                    ..WireOptions::default()
                };
                let error = wire_with_task_query(&p, apply, options, &|_| {
                    panic!("unrequested task backend")
                })
                .unwrap_err();
                assert_eq!(
                    error.to_string(),
                    crate::platform::cutover::CACHE_TTL_DEDICATED_ONLY
                );
                assert!(!p.journal().exists());
                assert_eq!(claude_before, fs::read(&p.claude_settings).unwrap());
            }
        }
    }

    #[test]
    fn r5_a7_launch_wiring_is_unavailable_unless_complete_dedicated_and_same_path() {
        let (_dir, p) = fixture();
        let user = user_of(&p);
        let settings = dedicated_settings(&p);
        let look = || launch_cache_ttl(&p.qb_home, Some(&settings));
        assert!(matches!(look(), Wiring::Unavailable(_)), "no journal");
        ttl_run(&p, true, None, false).unwrap();
        assert_eq!(look(), Wiring::Decided(Some(MainCacheTtl::OneHour)));
        let other = user.join("other.json");
        assert!(matches!(
            launch_cache_ttl(&p.qb_home, Some(&other)),
            Wiring::Unavailable(_)
        ));
        assert!(matches!(
            launch_cache_ttl(&p.qb_home, None),
            Wiring::Unavailable(_)
        ));
        let upper = PathBuf::from(settings.to_string_lossy().to_uppercase());
        assert_eq!(
            launch_cache_ttl(&p.qb_home, Some(&upper)),
            Wiring::Decided(Some(MainCacheTtl::OneHour))
        );
        // R2: spellings of the recorded path that the launcher can produce. A
        // USERPROFILE with a trailing backslash expands `%USERPROFILE%\.claude-qb`
        // to a doubled separator.
        // The fixture may already be a verbatim path; test both spellings.
        let full = user.to_string_lossy().into_owned();
        let user_text = full.strip_prefix(r"\\?\").unwrap_or(&full).to_owned();
        for spelling in [
            format!("{user_text}\\\\.claude-qb\\settings.json"),
            format!("\\\\?\\{user_text}\\.claude-qb\\settings.json"),
            format!("{user_text}\\.claude-qb\\settings.json"),
            format!("{user_text}/.claude-qb/settings.json"),
            format!("{user_text}\\.claude-qb\\settings.json\\"),
        ] {
            assert_eq!(
                launch_cache_ttl(&p.qb_home, Some(Path::new(&spelling))),
                Wiring::Decided(Some(MainCacheTtl::OneHour)),
                "{spelling}"
            );
        }
        // A launch under another profile does not own this journal's home.
        let elsewhere = user
            .with_file_name("other-profile")
            .join(".claude-qb")
            .join("settings.json");
        assert_eq!(
            launch_cache_ttl(&p.qb_home, Some(&elsewhere)),
            Wiring::Unavailable("--settings 경로가 기록과 다름")
        );
        let good = fs::read(p.journal()).unwrap();
        let edits: [fn(&mut Manifest); 4] = [
            |m: &mut Manifest| m.retained = true,
            |m: &mut Manifest| m.install_completed = Some(false),
            |m: &mut Manifest| m.claude_mode = ClaudeMode::Default,
            // No recorded dedicated settings path: nothing to compare against.
            |m: &mut Manifest| {
                m.entries
                    .retain(|e| e.path.file_name() != Some(std::ffi::OsStr::new("settings.json")))
            },
        ];
        for edit in edits {
            fs::write(p.journal(), &good).unwrap();
            let mut m = load_manifest(&p).unwrap();
            edit(&mut m);
            save_manifest(&p, &m).unwrap();
            assert!(matches!(look(), Wiring::Unavailable(_)));
        }
        fs::write(p.journal(), b"{broken").unwrap();
        assert!(matches!(look(), Wiring::Unavailable(_)));
    }

    /// R4: the preview judges a launch through the launcher's install-state gates
    /// and always shows the decision line.
    #[test]
    fn r5_a14_preview_applies_install_state_gates_and_always_shows_the_decision() {
        let (_dir, p) = fixture();
        ttl_run(&p, true, None, false).unwrap();
        let applied = output(&ttl_run(&p, false, None, false).unwrap());
        assert!(
            applied.contains("주 대화 캐시 수명 결정: 1h (그대로)"),
            "{applied}"
        );
        let good = fs::read(p.journal()).unwrap();

        let mut m = load_manifest(&p).unwrap();
        m.install_completed = Some(false);
        save_manifest(&p, &m).unwrap();
        let unfinished = output(&ttl_run(&p, false, None, false).unwrap());
        assert!(
            unfinished.contains("주 대화 캐시 수명 결정: 1h (그대로)"),
            "{unfinished}"
        );
        assert!(
            unfinished.contains("현재 폴더에서 claude-qb를 실행하면: 넣지 않음"),
            "{unfinished}"
        );
        assert_eq!(
            journal_wiring(&p.journal()),
            Wiring::Unavailable("설치가 완료되지 않음")
        );

        fs::write(p.journal(), &good).unwrap();
        let mut m = load_manifest(&p).unwrap();
        m.retained = true;
        m.claude_main_cache_ttl = Some(MainCacheTtl::Default);
        save_manifest(&p, &m).unwrap();
        let retained = decision_lines(&p, false, None).unwrap();
        assert!(
            retained
                .iter()
                .any(|l| l == "주 대화 캐시 수명 결정: 새 설치 → 1h"),
            "{retained:?}"
        );
        assert!(
            retained
                .iter()
                .any(|l| l.starts_with("현재 폴더에서 claude-qb를 실행하면: 넣지 않음")),
            "{retained:?}"
        );

        fs::write(p.journal(), b"{broken").unwrap();
        let broken = decision_lines(&p, false, None).unwrap();
        assert!(
            broken
                .iter()
                .any(|l| l == "주 대화 캐시 수명 결정: 연결 기록을 읽지 못함"),
            "{broken:?}"
        );
    }
}
