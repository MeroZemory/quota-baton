//! Generated Codex launcher shared by wiring and synthetic console tests.
use std::path::Path;

/// Format the launcher after the caller has validated the helper command path.
pub(crate) fn codex_launcher_bytes(helper: &Path) -> Vec<u8> {
    // Invoke the native helper directly. A redundant cmd /c or CALL would
    // reparse percent expressions inside the forwarded arguments.
    format!(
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
            "\"{}\" launch-client --client codex --command \"%APPDATA%\\npm\\codex.cmd\" -- %*\r\n",
            "set \"QB_EXIT=%errorlevel%\"\r\n",
            "chcp %QB_CODEPAGE% >nul\r\n",
            "endlocal & exit /b %QB_EXIT%\r\n",
        ),
        helper.display()
    )
    .into_bytes()
}

/// Launcher for the official standalone Codex install
/// (`%LOCALAPPDATA%\Programs\OpenAI\Codex\bin\codex.exe`).
///
/// The standalone binary reads the `CODEX_MANAGED_*` variables to decide how to
/// update itself, so the launcher clears them. `codex-qb update` skips the
/// account session and runs the shared update through the npm-directory
/// `codex.cmd` entry point. Keep the variable spelling for byte-exact upgrades.
pub(crate) fn codex_standalone_launcher_bytes(helper: &Path) -> Vec<u8> {
    let (head, tail) = standalone_parts();
    format!("{head}{}{tail}", helper.display()).into_bytes()
}

/// The helper path of a standalone launcher, when `bytes` is exactly that
/// launcher for some helper. The caller still validates the path itself.
pub(crate) fn standalone_helper(bytes: &[u8]) -> Option<std::path::PathBuf> {
    let (head, tail) = standalone_parts();
    let text = std::str::from_utf8(bytes).ok()?;
    let helper = text.strip_prefix(head)?.strip_suffix(tail)?;
    (!helper.is_empty() && !helper.contains(['"', '\r', '\n', '%']))
        .then(|| std::path::PathBuf::from(helper))
}

fn standalone_parts() -> (&'static str, &'static str) {
    (
        concat!(
            "@echo off\r\n",
            "setlocal DisableDelayedExpansion\r\n",
            "rem quota-baton dedicated Codex home\r\n",
            "set \"ERRORLEVEL=\"\r\n",
            "rem Update the shared standalone installation without launching an account session.\r\n",
            "if /I \"%~1\"==\"update\" goto update\r\n",
            "for /f \"tokens=2 delims=:\" %%P in ('chcp') do set \"QB_CODEPAGE=%%P\"\r\n",
            "chcp 65001 >nul\r\n",
            "for %%I in (.) do set \"QB_LAUNCHER_FOLDER=%%~nxI\"\r\n",
            "setlocal EnableDelayedExpansion\r\n",
            "title codex-qb · !QB_LAUNCHER_FOLDER!\r\n",
            "endlocal\r\n",
            "set \"CODEX_HOME=%USERPROFILE%\\.codex-acct\\qb\"\r\n",
            "set \"CODEX_MANAGED_BY_NPM=\"\r\n",
            "set \"CODEX_MANAGED_BY_BUN=\"\r\n",
            "set \"CODEX_MANAGED_BY_PNPM=\"\r\n",
            "set \"CODEX_MANAGED_BY_VITE_PLUS=\"\r\n",
            "set \"CODEX_MANAGED_PACKAGE_ROOT=\"\r\n",
            "\"",
        ),
        concat!(
            "\" launch-client --client codex --command ",
            "\"%LOCALAPPDATA%\\Programs\\OpenAI\\Codex\\bin\\codex.exe\" -- %*\r\n",
            "set \"QB_EXIT=%errorlevel%\"\r\n",
            "chcp %QB_CODEPAGE% >nul\r\n",
            "endlocal & exit /b %QB_EXIT%\r\n",
            "\r\n",
            ":update\r\n",
            "call \"%APPDATA%\\npm\\codex.cmd\" %*\r\n",
            "endlocal & exit /b %errorlevel%\r\n",
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Synthetic standalone launcher with a quoted helper path.
    const HAND_CONVERTED: &str = r#"@echo off
setlocal DisableDelayedExpansion
rem quota-baton dedicated Codex home
set "ERRORLEVEL="
rem Update the shared standalone installation without launching an account session.
if /I "%~1"=="update" goto update
for /f "tokens=2 delims=:" %%P in ('chcp') do set "QB_CODEPAGE=%%P"
chcp 65001 >nul
for %%I in (.) do set "QB_LAUNCHER_FOLDER=%%~nxI"
setlocal EnableDelayedExpansion
title codex-qb · !QB_LAUNCHER_FOLDER!
endlocal
set "CODEX_HOME=%USERPROFILE%\.codex-acct\qb"
set "CODEX_MANAGED_BY_NPM="
set "CODEX_MANAGED_BY_BUN="
set "CODEX_MANAGED_BY_PNPM="
set "CODEX_MANAGED_BY_VITE_PLUS="
set "CODEX_MANAGED_PACKAGE_ROOT="
"C:\Synthetic Programs\quota-baton\quota-baton.exe" launch-client --client codex --command "%LOCALAPPDATA%\Programs\OpenAI\Codex\bin\codex.exe" -- %*
set "QB_EXIT=%errorlevel%"
chcp %QB_CODEPAGE% >nul
endlocal & exit /b %QB_EXIT%

:update
call "%APPDATA%\npm\codex.cmd" %*
endlocal & exit /b %errorlevel%
"#;

    #[test]
    fn standalone_launcher_equals_the_hand_converted_file_and_parses_back() {
        let helper = Path::new(r"C:\Synthetic Programs\quota-baton\quota-baton.exe");
        let expected = HAND_CONVERTED.replace('\n', "\r\n").into_bytes();
        assert_eq!(codex_standalone_launcher_bytes(helper), expected);
        assert_eq!(standalone_helper(&expected).as_deref(), Some(helper));
        // The npm-shim launcher and anything else do not parse as standalone.
        assert_eq!(standalone_helper(&codex_launcher_bytes(helper)), None);
        let mut longer = expected.clone();
        longer.extend_from_slice(b"rem\r\n");
        assert_eq!(standalone_helper(&longer), None);
        let quoted = codex_standalone_launcher_bytes(Path::new(r#"C:\a" & calc & "\q.exe"#));
        assert_eq!(standalone_helper(&quoted), None);
    }
}
