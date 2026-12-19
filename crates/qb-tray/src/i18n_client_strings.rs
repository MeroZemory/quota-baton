//! Client presentation copy only; protocol codes and account metadata stay unchanged.
pub(crate) const STRINGS: &[(&str, &str)] = &[
    (
        "내 주간 목표 · {0}까지 {1}% 남기기\n{2}시간 {3}분 남음 · 시간당 {4}%p 필요\n현재 잔여량 {5}% · 목표 잔여량 {6}%",
        "My weekly goal · {1}% left by {0}\n{2}h {3}m left · Need {4} pp/h\nRemaining: {5}% · Target: {6}%",
    ),
    (
        "리셋권 {0}개 만료 · {1}\n{2}시간 {3}분 남음\n{4} 목표 사용률 {5}% · 현재 {6}%",
        "Reset credits expiring: {0} · {1}\n{2}h {3}m left\n{4} target used {5}% · current {6}%",
    ),
    ("일부 모델 한도", "Model limit"),
    (
        "예약분 도달 · 새 요청 안 받음",
        "Reserve reached · no new requests",
    ),
    ("모델 주간", "Model weekly"),
    ("{0} 주간", "{0} weekly"),
    (
        "{0} 한도 도달 · 다른 모델 사용 가능",
        "{0} limit reached · Other models available",
    ),
    (
        "{0} 한도 도달 · 해당 모델만 제한",
        "{0} limit reached · This model only",
    ),
    ("로그인 요청이 올바르지 않습니다", "Invalid sign-in request"),
    (
        "로그인 응답을 확인할 수 없습니다",
        "Could not confirm the sign-in response",
    ),
    ("먼저 다시 로그인해 주세요.", "Sign in again first."),
    ("계정을 먼저 켜 주세요.", "Enable this account first."),
    (
        "계정 상태를 먼저 확인해 주세요.",
        "Check the account status first.",
    ),
    ("리셋권 사용 중…", "Using reset credit…"),
    ("기록된 만료 {0}", "Recorded expiry {0}"),
    ("리셋권 · 확인 전", "Reset credits · not observed"),
    ("리셋권을 새로고침해 주세요.", "Refresh reset credits."),
    ("리셋권 · 지원 안 함", "Reset credits · unsupported"),
    ("만료 없음", "Never expires"),
    ("만료 확인 전", "Expiry unknown"),
    ("리셋권 확인 전", "Reset credits not checked yet"),
    (
        "계정 메뉴에서 ‘리셋권 확인’을 선택하세요.",
        "Select “Check reset credits” in the account menu.",
    ),
    ("리셋권 없음", "No reset credits"),
    ("리셋권 {0}개", "Reset credits: {0}"),
    (
        "리셋권 {0}개 · 만료 없음",
        "Reset credits: {0} · never expires",
    ),
    ("리셋권: {0}", "Reset credit: {0}"),
    ("{0}일 후", "in {0} days"),
    ("{0}일 전", "{0} days ago"),
    ("1일 후", "in 1 day"),
    ("1일 전", "1 day ago"),
    ("{0}시간 후", "in {0} hours"),
    ("1시간 후", "in 1 hour"),
    ("1시간 전", "1 hour ago"),
    ("{0}분 후", "in {0} min"),
    ("1분 이내", "in under 1 min"),
    ("Codex 계정", "Codex account"),
    (
        "초기화할 사용 한도를 확인하지 못했습니다.",
        "Could not verify which usage limits will be reset.",
    ),
    (
        "사용 후 남는 리셋권: {0}개",
        "Reset credits remaining after use: {0}",
    ),
    (
        "사용 후 남는 리셋권: 확인 전",
        "Reset credits remaining after use: unknown",
    ),
    (
        "리셋권 · 오래된 정보 · 제공자 보고 {0}",
        "Reset credits · stale · provider reported {0}",
    ),
    ("리셋권 0개", "Reset credits: 0"),
    (
        "리셋권 {0}개 · 가장 빠른 만료 {1}",
        "Reset credits: {0} · earliest expiry {1}",
    ),
    (
        "리셋권 · 제공자 보고 {0} · 상세·만료 확인 필요",
        "Reset credits · provider reported {0} · details/expiry unverified",
    ),
    (
        "수량·자격·만료를 확인하려면 새로고침하세요.",
        "Refresh to verify count, eligibility and expiry.",
    ),
    ("확인 시각 {0}", "Observed {0}"),
    (
        "사용을 확정하면 만료가 가장 빠른 리셋권부터 차감됩니다.",
        "If you confirm, the credit that expires first will be used.",
    ),
    (
        "리셋권 정보가 변경되었거나 만료되었습니다. ‘리셋권 확인’을 다시 열어 주세요.",
        "Reset-credit information changed or expired. Open “Check reset credits” again.",
    ),
    ("사용 가능한 리셋권이 없습니다.", "No usable reset credits."),
    (
        "리셋권 상세 정보가 불완전하여 가장 빠른 만료를 확인할 수 없습니다.",
        "Reset-credit details are incomplete; earliest expiry cannot be verified.",
    ),
    (
        "리셋권 사용 자격을 확인하지 못했습니다.",
        "Reset-credit eligibility could not be verified.",
    ),
    (
        "리셋권 만료를 확인하지 못했습니다.",
        "Reset-credit expiry could not be verified.",
    ),
    (
        "리셋권 정보가 올바르지 않습니다. 새로고침하세요.",
        "Reset-credit information is invalid. Refresh it.",
    ),
    (
        "사용 결과를 확인하지 못했습니다. 상태를 다시 확인해 주세요.",
        "Could not confirm the outcome. Refresh the status before using another credit.",
    ),
    (
        "리셋권을 확인하지 못했습니다. 새로고침하세요.",
        "Could not check reset credits. Refresh the status.",
    ),
    (
        "리셋권 응답이 너무 큽니다",
        "Reset-credit response is too large",
    ),
    ("계정 번호가 올바르지 않습니다", "Invalid account ID"),
    (
        "리셋권을 사용했습니다. 사용량·리셋권 정보는 새로고침이 필요합니다.",
        "Reset credit used. Usage and reset-credit information need refreshing.",
    ),
    ("리셋권 1개를 사용했습니다.", "Used one reset credit."),
    (
        "이 리셋권은 이미 사용되었습니다.",
        "This reset credit was already used.",
    ),
    (
        "초기화할 Codex 한도가 없습니다.",
        "No eligible Codex limits to reset.",
    ),
    ("리셋권 확인 중…", "Checking reset credits…"),
    ("리셋권 새로고침", "Refresh reset credits"),
    ("리셋권 1개 사용", "Use one reset credit"),
    ("리셋권 · 계정 메뉴…", "Reset credits · account menu…"),
    ("세션 번호가 올바르지 않습니다", "Invalid session ID"),
    (
        "대시보드 세션 응답이 요청과 다릅니다",
        "Session response does not match the requested session",
    ),
    (
        "기록 조회 기간이 올바르지 않습니다",
        "Invalid activity range",
    ),
    (
        "대시보드 응답 형식이 올바르지 않습니다",
        "Invalid dashboard response",
    ),
    (
        "대시보드 응답이 너무 큽니다",
        "Dashboard response is too large",
    ),
    (
        "계정 메뉴에서 다시 로그인하세요",
        "Sign in again from the account menu",
    ),
    (
        "갱신 응답을 확인할 수 없습니다",
        "Could not verify refresh response",
    ),
    (
        "CPA가 갱신하는 계정입니다",
        "This account is refreshed by the integration",
    ),
    (
        "드레인 해제 후 다시 시도하세요",
        "Turn off drain and try again",
    ),
    (
        "이전 갱신 결과가 불확실합니다 · CLI의 --force를 확인하세요",
        "Previous refresh result is uncertain · Check CLI --force",
    ),
    ("잠시 후 다시 갱신해 주세요", "Try refreshing again later"),
    ("계정을 찾을 수 없습니다", "Account not found"),
    ("잠시 후 다시 시도해 주세요", "Try again shortly"),
    ("요청을 처리하지 못했습니다", "Request failed"),
    (
        "코어 응답을 읽지 못했습니다",
        "Could not read core response",
    ),
    (
        "코어 health가 false입니다 ({})",
        "Core health is false ({})",
    ),
    (
        "제공자: {}\n이메일: {}\n요금제: {}\n제공자 계정 ID: {}\n원본 경로: {}\n마지막 갱신: {}\n파일 수정 시각: {}\n원래 앱 실행 중: {}{}",
        "Provider: {}\nEmail: {}\nPlan: {}\nProvider account ID: {}\nSource path: {}\nLast refresh: {}\nFile modified: {}\nOriginal app running: {}{}",
    ),
    (
        "예 · 먼저 종료하고 다시 검사하세요",
        "Yes · Close it and check again",
    ),
    ("예 · 계속 진행할 수 있습니다", "Yes · You can continue"),
    (
        "확인하지 못했습니다. 다시 검사하세요.",
        "Could not check. Inspect again.",
    ),
    ("감지되지 않음 (최선의 확인)", "Not detected (best effort)"),
    (
        "\n기존 계정: {} · 다음 단계에서 교체 확인이 필요합니다",
        "\nExisting account: {} · Confirm replacement in the next step",
    ),
    (
        "가져오면 quota-baton이 이 계정의 토큰을 관리합니다. 원래 앱({})은 로그아웃되며, 다시 쓰려면 그 앱에서 새로 로그인해야 합니다. 원래 앱이 켜져 있으면 먼저 종료하세요.",
        "Importing lets quota-baton manage this account's tokens. The original app ({}) will be signed out. To use it again, sign in there. Close the original app before continuing.",
    ),
    (
        "계정을 가져오면 quota-baton이 토큰 관리 권한을 넘겨받아 즉시 토큰을 갱신합니다. 기존 Claude 세션은 열어 두어도 됩니다. 인증이 만료되면 해당 세션에서 다시 로그인해야 할 수 있습니다.",
        "When you transfer this account, quota-baton takes over token management and immediately refreshes the credentials. Existing Claude sessions can stay open. If their authentication expires, you may need to sign in again.",
    ),
    ("추가 사용 포함 주간", "Weekly including extra usage"),
    ("Cowork 주간", "Cowork weekly"),
    ("모델별 주간", "Model weekly"),
    ("연결 앱 주간", "Connected apps weekly"),
    ("사용 한도", "Usage limits"),
    (
        "이 계정에서는 리셋권을 사용할 수 없습니다.",
        "This account is not eligible for reset credits.",
    ),
    (
        "이 리셋권은 지금 사용할 수 없습니다.",
        "This reset credit cannot be used now.",
    ),
    ("잠시 후 다시 시도해 주세요.", "Try again shortly."),
    ("다시 사용할 수 있는 시각: {0}", "Available again: {0}"),
    (
        "한도에 도달했을 때만 사용할 수 있습니다.",
        "Can only be used when a limit is reached.",
    ),
    (
        "이 리셋권은 일시 중지되어 있습니다.",
        "This reset credit is paused.",
    ),
    (
        "이 리셋권은 만료되었습니다.",
        "This reset credit has expired.",
    ),
    (
        "5시간 한도 때문에 지금 사용할 수 없습니다.",
        "The 5-hour limit prevents use right now.",
    ),
    (
        "주간 한도 때문에 지금 사용할 수 없습니다.",
        "The weekly limit prevents use right now.",
    ),
    (
        "Opus 한도 때문에 지금 사용할 수 없습니다.",
        "The Opus limit prevents use right now.",
    ),
    (
        "Sonnet 한도 때문에 지금 사용할 수 없습니다.",
        "The Sonnet limit prevents use right now.",
    ),
    (
        "현재 도달한 한도를 초기화할 수 없습니다.",
        "Cannot clear the limit currently reached.",
    ),
    (
        "현재 연결 방식에서는 리셋권을 사용할 수 없습니다.",
        "Reset credits are unavailable through this connection.",
    ),
    (
        "Claude Code를 업데이트한 후 다시 확인해 주세요.",
        "Update Claude Code, then check again.",
    ),
    (
        "리셋권 정보가 변경되었습니다. 다시 확인해 주세요.",
        "Reset credit details changed. Check again.",
    ),
    (
        "초기화: {0} · {1}회 남음 · {2}",
        "Clears: {0} · {1} uses left · {2}",
    ),
    ("{0} {1}개", "{0}: {1}"),
    ("리셋권 · {0}", "Reset credits · {0}"),
    (" · 가장 빠른 만료 {0}", " · Earliest expiry {0}"),
    ("Claude 계정", "Claude account"),
    ("{0} 리셋권 상세 정보", "{0} reset credit details"),
    ("사용 후 남는 횟수: {0}", "Uses left after reset: {0}"),
    ("초기화했습니다: {0}", "Reset: {0}"),
    ("남은 횟수: {0}", "Uses left: {0}"),
    ("주간 초기화 시각: {0}", "Weekly reset: {0}"),
    ("사용할 리셋권을 선택하세요.", "Choose a reset credit."),
    (
        "Claude Code 사용 자격이 필요합니다.",
        "Claude Code access is required.",
    ),
    (
        "계정 인증이 거절되었습니다. 갱신 상태를 확인해 주세요.",
        "Account authentication was refused. Check its refresh status.",
    ),
    (
        "요청이 많습니다. 잠시 후 다시 확인해 주세요.",
        "Too many requests. Check again shortly.",
    ),
    ("{0} · 오래된 정보", "{0} · stale"),
    ("{0} · 추천", "{0} · Recommended"),
    (
        "모든 사용 한도 (5시간 · 주간 · 모델별)",
        "All usage limits (5-hour, weekly, per-model)",
    ),
    ("초기화: {0} · {1} · {2}", "Clears: {0} · {1} · {2}"),
    ("1회 남음", "1 use left"),
    ("{0}회 남음", "{0} uses left"),
    ("만료: {0}", "Expires: {0}"),
    (
        "이 화면에서는 리셋권이 차감되지 않습니다.",
        "No reset credits are deducted on this screen.",
    ),
    (
        "우선 사용 대상: {0} 만료 ({1})",
        "First credit to be used: expires {0} ({1})",
    ),
    (
        "우선 사용 대상: {0} 만료",
        "First credit to be used: expires {0}",
    ),
    (
        "우선 사용 대상: 만료일이 없는 리셋권",
        "First credit to be used: no expiration date",
    ),
    (
        "사용을 확정하면 이 계정의 Codex 사용 한도가 초기화됩니다.",
        "If you confirm, this account's Codex usage limits will be reset.",
    ),
    (
        "사용을 확정하면 이 계정의 {0}가 초기화됩니다.",
        "If you confirm, {0} on this account will be reset.",
    ),
    (
        "사용을 확정하면 이 계정의 {0} 사용 한도가 초기화됩니다.",
        "If you confirm, this account's {0} usage limits will be reset.",
    ),
];
