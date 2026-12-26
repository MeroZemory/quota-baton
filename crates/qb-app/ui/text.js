"use strict";
// Shared words. One name per concept; the page never invents a second one.
window.QB = window.QB || {};
(() => {
    QB.lang = "ko";
    const t = QB.t = (ko, en) => QB.lang === "en" ? en : ko;
    QB.locale = () => t("ko-KR", "en-US");
    QB.words = {
        provider: p => p === "codex" ? "Codex" : "Claude",
        // The host names unusual windows itself ("기간 미상 1"); the common three use these words.
        window: w => ({"5h":t("5시간","5-hour"), "7d":t("주간","Weekly"), "30d":t("30일","30-day")})[w.name || w] || w.label || w.name || w,
        keep: () => t("남겨 둘 양","Keep unused"),
        // States of one account: short label, tone, icon.
        state: (s, said) => ({
            in_use:[t("사용 중","In use"),"use","activity"],
            ready:[t("사용 가능","Ready"),"plain","check"],
            drain:[t("새 대화 안 받음","No new conversations"),"off","nochat"],
            paused:[t("일시정지","Paused"),"off","pause"],
            disabled:[t("꺼짐","Off"),"off","power"],
            quota:[t("한도 소진","Limit reached"),"limit","ban"],
            reserve:[t("남겨 둘 양에 도달","At kept amount"),"warn","shield"],
            credits:[t("유료 크레딧 사용 중","Using paid credits"),"warn","coins"],
            auth:[t("인증 확인 중","Checking sign-in"),"warn","refresh"],
            relogin:[t("다시 로그인 필요","Sign in again"),"bad","login"],
            link_stale:[t("원본 앱의 로그인이 오래됨","Linked sign-in is out of date"),"bad","login"],
            store_error:[t("인증 저장 오류","Could not save sign-in"),"bad","alert"],
            payment:[t("결제 문제","Payment problem"),"bad","alert"],
            permission:[t("권한 없음","No permission"),"bad","alert"],
            plan_without_claude_code:[t("이 요금제로는 사용 불가","Plan cannot be used"),"off","ban"],
        })[s] || [said ? QB.pick(said) : t("상태 확인 전","Not checked yet"),"off","info"],
    };
    QB.autoEvent = k => ({scheduled:t("만료 직전 확인 예정","will check just before expiry"), used:t("1개 사용함","used one"), low_benefit:t("쓰지 않음, 한도 사용률 5% 미만","not used, under 5% of the limit used"), changed:t("쓰지 않음, 조건이 바뀜","not used, conditions changed"), unavailable:t("쓰지 않음, 최신 상태 확인 실패","not used, could not verify"), not_applied:t("초기화가 적용되지 않음, 확인 필요","reset did not apply, check it"),
        rapid_stop:t("모두 중지됨, 1시간 안 두 번째 시도","all stopped, second attempt within an hour"), uncertain_stop:t("모두 중지됨, 결과 확인 불가","all stopped, outcome uncertain"), storage_stop:t("모두 중지됨, 안전 기록 저장 실패","all stopped, safety record failed"), clock_stop:t("모두 중지됨, 시계 변경","all stopped, clock change"), stopped:t("사용자가 모두 중지함","you stopped all")})[k] || "";
    // English needs the singular.
    QB.count = (n, one, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;
    // Fixed error codes only. Unknown text from the host is never shown.
    QB.errorText = code => ({
        conflict:t("다른 곳에서 설정이 바뀌었습니다. 최신 값으로 다시 확인하세요.","These settings changed elsewhere. Check the latest values."),
        invalid:t("입력한 값을 확인하세요.","Check the value you entered."),
        invalid_caps:t("금액과 만료 시각을 확인하세요.","Check the amounts and the expiry time."),
        invalid_key:t("Claude API 키 한 개만 넣으세요.","Provide exactly one Claude API key."),
        invalid_label:t("키 이름을 확인하세요.","Check the key name."),
        duplicate:t("이미 등록한 키입니다.","This key is already registered."),
        verify_first:t("키 확인을 눌러 조직을 먼저 확인하세요.","Verify the key first to confirm its organization."),
        verification_failed:t("키를 확인하지 못했습니다. 키의 권한과 연결 상태를 확인하세요.","The key could not be verified. Check its permissions and your connection."),
        quarantined:t("이 조직의 유료 사용이 차단되었습니다.","Paid use is blocked for this organization."),
        not_quarantined:t("이미 차단이 풀린 조직입니다.","This organization is not blocked."),
        key_registered_not_enabled:t("키는 등록했지만 켜지지 않았습니다. 키와 한도를 확인한 뒤 켜세요.","The key was added but is still off. Check it and its limits, then turn it on."),
        key_not_found:t("키를 찾지 못했습니다.","That key was not found."),
        too_large:t("입력이 너무 깁니다. 키 한 개만 넣으세요.","That is too long. Provide one key only."),
        storage:t("설정을 저장하는 곳에 연결할 수 없습니다. 바뀐 것은 없습니다.","The settings store cannot be reached. Nothing was changed."),
        charge_uncertain:t("과금 여부가 불확실한 요청이 있어 차단을 해제할 수 없습니다.","A request may have been charged, so the block cannot be cleared."),
        pending:t("유료 요청이 끝난 뒤 다시 시도하세요.","Try again after the paid request finishes."),
        consent_required:t("유료 사용을 켜려면 확인이 필요합니다.","Paid use needs your confirmation."),
        account_not_found:t("계정을 찾지 못했습니다.","That account was not found."),
        core_unavailable:t("코어에 연결할 수 없습니다. 바뀐 것은 없습니다.","The core cannot be reached. Nothing was changed."),
        core_rejected:t("코어가 요청을 받아들이지 않았습니다.","The core refused the request."),
        phrase:t("동의 문구를 정확히 입력하세요.","Type the consent phrase exactly."),
        preview_expired:t("확인 시간이 지났습니다. 다시 확인하세요.","The confirmation expired. Check again."),
        training_refused:t("Anthropic이 이 계정의 변경을 받아들이지 않았습니다. claude.ai의 설정 › 개인정보 보호에서 확인하세요.","Anthropic did not accept the change for this account. Check Settings › Privacy on claude.ai."),
        training_unavailable:t("지금은 Anthropic에 확인할 수 없습니다. 바뀐 것은 없습니다.","Anthropic cannot be asked right now. Nothing was changed."),
        rate_limited:t("너무 자주 확인했습니다. 잠시 뒤 다시 시도하세요.","Checked too often. Try again shortly."),
        reset_check_failed:t("리셋권을 확인하지 못했습니다. 쓰지는 않았습니다.","The reset credits could not be checked. None was used."),
        tray_unavailable:t("트레이가 응답하지 않습니다. 바뀐 것은 없습니다.","The tray is not responding. Nothing was changed."),
        unknown_result:t("결과를 확인하지 못했습니다. 현재 상태를 확인하세요.","The outcome is unknown. Check the current state."),
        busy:t("앞선 작업이 끝난 뒤 다시 시도하세요.","Try again when the current action finishes."),
        timeout:t("응답이 늦어 결과를 확인하지 못했습니다. 현재 상태를 확인하세요.","No answer in time. Check the current state."),
        reset_unknown:t("리셋권을 썼는지 확인하지 못했습니다. ‘리셋권 확인’을 눌러 확인하기 전에는 다시 쓸 수 없습니다.","It is unknown whether the credit was used. Check your credits before using another."),
        reset_refused:t("지금은 리셋권을 쓸 수 없습니다. 쓰지 않았습니다.","A credit cannot be used now. None was used."),
        login_unknown:t("로그인이 끝났는지 확인하지 못했습니다. 계정 목록을 확인하세요.","It is unknown whether the sign-in finished. Check the account list."),
        login_failed:t("로그인을 시작하지 못했습니다. 잠시 뒤 다시 시도하세요.","Sign-in could not start. Try again shortly."),
        login_busy:t("진행 중인 로그인이 있습니다.","Another sign-in is in progress."),
        expired:t("창의 연결이 만료되었습니다. 창을 닫고 트레이에서 다시 여세요.","This window's session expired. Close it and reopen from the tray."),
    })[code] || t("요청을 처리하지 못했습니다. 현재 상태를 확인하세요.","The request could not be completed. Check the current state.");

    const pad = n => String(n).padStart(2, "0");
    const DAY = 86400000;
    const F = QB.fmt = {
        time: d => `${pad(d.getHours())}:${pad(d.getMinutes())}`,
        // Short form for lists: today = clock time, otherwise date + time.
        when(iso, now = QB.now()) {
            if (!iso) return t("시각 모름","Time unknown");
            const d = new Date(iso);
            const n = new Date(now);
            if (d.toDateString() === n.toDateString()) return F.time(d);
            return `${d.getMonth() + 1}/${d.getDate()} ${F.time(d)}`;
        },
        // Shortest form, beside a reset icon: a clock time within a day, else whole days.
        soon(iso, now = QB.now()) {
            const ms = new Date(iso) - now;
            return ms < DAY ? F.time(new Date(iso)) : t(`${Math.floor(ms / DAY)}일 뒤`, `${Math.floor(ms / DAY)}d`);
        },
        // Long form for one account: adds the weekday.
        whenLong(iso, now = QB.now()) {
            if (!iso) return t("시각 모름","Time unknown");
            const d = new Date(iso);
            const n = new Date(now);
            if (d.toDateString() === n.toDateString()) return `${t("오늘","today")} ${F.time(d)}`;
            const day = d.toLocaleDateString(QB.locale(), {weekday:"short"});
            return `${d.getMonth() + 1}/${d.getDate()}(${day}) ${F.time(d)}`;
        },
        span(ms) {
            const m = Math.max(0, Math.round(ms / 60000));
            if (m < 60) return t(`${m}분`, `${m} min`);
            const h = Math.floor(m / 60);
            if (h < 48) return t(`${h}시간${m % 60 ? ` ${m % 60}분` : ""}`, `${h}h${m % 60 ? ` ${m % 60}m` : ""}`);
            return t(`${Math.floor(h / 24)}일${h % 24 ? ` ${h % 24}시간` : ""}`, `${Math.floor(h / 24)}d${h % 24 ? ` ${h % 24}h` : ""}`);
        },
        ago(iso) {
            const ms = QB.now() - new Date(iso);
            return ms < 60000 ? t("방금","just now") : t(`${F.span(ms)} 전`, `${F.span(ms)} ago`);
        },
        num: n => Number(n).toLocaleString(QB.locale()),
        DAY,
    };
    // Money is micro-dollars. Text is converted once; no floating-point multiplication.
    QB.micros = value => {
        const parts = /^([0-9]+)(?:\.([0-9]{1,6}))?$/.exec(value.trim());
        if (!parts) return null;
        const amount = Number(parts[1] + (parts[2] || "").padEnd(6, "0"));
        return Number.isSafeInteger(amount) && amount > 0 ? amount : null;
    };
    QB.decimal = value => {
        if (!Number.isSafeInteger(value) || value < 0) return "";
        const digits = String(value).padStart(7, "0");
        return digits.slice(0, -6) + "." + digits.slice(-6).replace(/(?<=\d{2})0+$/, "");
    };
    QB.money = value => QB.decimal(value) ? "$" + QB.decimal(value) : "—";
})();
