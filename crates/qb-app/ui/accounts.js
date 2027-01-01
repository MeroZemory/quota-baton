"use strict";
// Accounts: every account on the left, everything about the selected one on the right.
(() => {
    const {t, h, icon, button, fmt} = QB;
    const W = QB.words;
    const pages = QB.pages = QB.pages || {};
    const account = id => QB.state.accounts.find(a => a.id === id);
    // 일시정지나 사용량 변화로 순서가 바뀌지 않도록 인증 상태만 비교한다.
    QB.accountsForDisplay = (state, provider) => state.accounts
        .filter(a => a.provider === provider)
        .sort((a, b) => Number(a.login?.ok === false) - Number(b.login?.ok === false));
    QB.accountName = id => { const a = account(id); return a ? QB.nameText(a.name) : t("삭제된 계정","Removed account"); };
    QB.accountLink = id => { const a = account(id);
        return a ? h("button.link", {type:"button", "data-key":`to:${id}`, onclick:() => QB.go({page:"accounts", account:id})}, QB.providerMark(a.provider), QB.name(a.name))
            : h("span.muted", null, t("삭제된 계정","Removed account")); };

    // The two rows every account shows. Which window is which comes from the host's fields, not from its name.
    QB.mainWindows = a => { const week = a.windows.find(w => w.reserve_field === "7d") || a.windows.find(w => w.name === "7d"); return [a.windows.find(w => w !== week && w.reserve_field === "5h") || a.windows.find(w => w !== week), week]; };
    const crowdedAt = a => a.effective_spread_threshold !== null && a.active_conversations >= a.effective_spread_threshold;
    const idle = a => ["paused", "disabled"].includes(a.user_state);
    const floor = (a,w) => QB.codexPace?.reserveFloor(a,w) ?? w.reserve_pct;
    const reserveUntil = a => QB.codexPace?.reserveUntil(a) || 0;
    const included = (a, field) => a["reserve_" + field] > 0 && a["reserve_" + field] < 100 && !!reserveUntil(a);
    const tone = (a, w) => idle(a) || w.stale ? "off" : w.limited === "quota" ? "limit" : w.limited === "reserve" || w.remaining_pct < 30 ? w.remaining_pct < 10 ? "bad" : "warn" : "ok";
    const say = w => w.remaining_pct === null ? t("확인 전","Unknown") : w.below_one_pct ? "<1%" : `${w.remaining_pct}%`;
    QB.bar = (a, w, cls = "", full = true) => h("div.bar", {class:`${tone(a, w)} ${cls}`, role:"img", "aria-label":[
            `${W.window(w)} ${t("남은 사용량","left")} ${say(w)}`,
            floor(a,w) ? `${W.keep()} ${floor(a,w)}%` : included(a,w.reserve_field) ? t("예약분 포함","Reserves included") : "",
            w.pace_pct !== null ? t(`고르게 쓸 때 ${w.pace_pct}%`, `even use ${w.pace_pct}%`) : ""].filter(Boolean).join(", ")},
        h("i.fill", {vars:{"--v":`${w.remaining_pct ?? 0}%`}}),
        floor(a,w) ? h("i.kept", {vars:{"--v":`${floor(a,w)}%`}}) : null,
        full && w.goal_pct !== null && h("i.tick.goal", {vars:{"--v":`${w.goal_pct}%`}, title:w.goal_tooltip || t(`직접 정한 주간 목표 ${w.goal_pct}%`, `Your own weekly goal ${w.goal_pct}%`)}),
        full && w.expiry_marks.map(m => h("i.tick.credit", {vars:{"--v":`${m.pct}%`}, title:QB.pick(m.tooltip)})),
        w.pace_pct !== null && !w.stale && h("i.tick.pace", {vars:{"--v":`${w.pace_pct}%`}, title:t(`고르게 썼다면 지금 ${w.pace_pct}%`, `Even use would leave ${w.pace_pct}% now`)}));

    // 배너는 페이지보다 먼저 갱신된다. 연결이 끊긴 직후에도 이전 판정을 현재 값으로 읽지 않는다.
    const connected = () => !!QB.state.data_at && !document.querySelector('#banner [data-key="lost:logs"]');
    const windows = [["5h", "short"], ["7d", "weekly"]];
    const reached = r => r?.cause === "crossed" || r?.cause === "full";
    const known = r => typeof r?.new_allowed === "boolean" && typeof r.assigned_allowed === "boolean";
    const modeName = r => r.flexible && r.cause !== "full" ? t("유연", "Flexible") : t("고정", "Fixed");
    const unknown = () => t("판정 확인 필요", "Status unknown");
    const permission = r => !known(r) ? unknown()
        : r.new_allowed ? r.assigned_allowed ? t("새 대화·기존 대화 허용", "New and assigned chats allowed") : t("새 대화만 허용", "New chats only")
        : r.assigned_allowed ? t("기존 배정만 허용", "Assigned chats only") : t("다음 요청 차단", "Next requests blocked");
    const policyState = a => ["in_use", "ready", "reserve", "drain"].includes(a.state);
    // 창별 근거는 차단한 창부터 읽고 전체 판정은 코어가 합친 값만 사용한다.
    QB.reserveView = (a, live = connected()) => {
        const r = live && a.reserve_status;
        const facts = windows.map(([field, key]) => ({field, value:r?.[key]}));
        const concerns = facts.filter(({value}) => value?.cause);
        const missing = facts.some(({field, value}) => !value &&
            ((a[`reserve_${field}`] > 0 && !(live && included(a,field)))
                || a.windows.some(w => w.reserve_field === field && floor(a,w) > 0)));
        if (!concerns.length && a.state !== "reserve" && !missing) return null;
        const stop = concerns.find(({value}) => reached(value) && value.assigned_allowed === false);
        const uncertain = !known(r) || !concerns.length || (!stop && (missing || concerns.some(({value}) => !reached(value) || !known(value))));
        const source = stop || concerns.find(({value}) => !value.assigned_allowed) || concerns.find(({value}) => !value.new_allowed) || concerns[0];
        const reason = source ? `${W.window(source.field)} ${modeName(source.value)}` : t("남겨 둘 양", "Reserve");
        const count = Number.isSafeInteger(r?.inflight) && r.inflight >= 0
            ? t(`처리 중인 요청 ${r.inflight}건`, `${r.inflight} request${r.inflight === 1 ? "" : "s"} in progress`) : "";
        const other = !policyState(a) ? W.state(a.state, a.state_text)[0]
            : a.credits?.protected ? t("유료 크레딧 보호", "Paid credits protected")
            : a.login?.ok === false ? t("다시 로그인 필요", "Sign in again")
            : a.drain || a.state === "drain" ? t("새 배정 꺼짐", "New assignments off")
            : a.pool_eligible === false && r?.new_allowed ? t("새 배정 제외", "Outside new assignment pool")
            : a.pool_eligible == null && r?.new_allowed ? t("배정 여부 확인 필요", "Assignment unknown") : "";
        const decision = uncertain ? unknown() : other && r.new_allowed && r.assigned_allowed
            ? t("남겨 둘 양 기준 통과", "Reserve check passed") : permission(r);
        const headline = [reason, decision].join(" · ");
        const line = !concerns.length && a.state !== "reserve" ? "" : other || (uncertain ? unknown() :
            [modeName(source.value), !r.new_allowed && r.assigned_allowed ? t("기존 대화만 허용", "Assigned only")
                : r.new_allowed && r.assigned_allowed ? t("새 대화도 허용", "New chats allowed") : decision].join(" · "));
        const help = [other, source ? t(`남겨 둘 양 기준 · ${headline}`, `Reserve rule · ${headline}`) : headline,
            count && t(`${count} (연결 및 재시도 포함)`, `${count} (including connection attempts and retries)`),
            !uncertain && t("기존 대화는 이미 이 계정에 배정된 대화입니다. 다음 요청마다 모델과 대화별 조건을 다시 확인합니다.", "Assigned chats are already on this account. Model and chat rules are checked on each request.")].filter(Boolean).join(". ");
        return {headline, line, other, help, count, uncertain};
    };
    QB.reserveEffect = (a, w, changed, live = connected()) => {
        const r = live && a.reserve_status?.[w.reserve_field === "5h" ? "short" : "weekly"];
        const saved = a["reserve_" + w.reserve_field] ?? w.reserve_pct;
        if (live && included(a,w.reserve_field) && !floor(a,w)) {
            const mode = a.quota_policy?.["soft_" + w.reserve_field] ? t("유연","Flexible") : t("고정","Fixed");
            const note = t("조절 중 예약분 포함","Reserves included during control");
            return [changed ? t(`저장 전 · 저장값 ${saved}% ${mode} · ${note}`, `Unsaved · Saved ${saved}% ${mode} · ${note}`) : note, "warn"];
        }
        const uncertain = saved && (!known(r) || (r.cause !== null && !reached(r)));
        const effect = uncertain ? unknown() : reached(r) ? (r.new_allowed && r.assigned_allowed
            ? t("이 기준 통과", "Passes this rule") : r.assigned_allowed
            ? t("이 기준은 기존 대화만 통과", "Only assigned chats pass this rule") : permission(r)) : "";
        const text = changed ? [t("저장 전", "Unsaved"), saved
            ? t(`현재 ${saved}% ${r ? modeName(r) : ""}`, `Current ${saved}% ${r ? modeName(r) : ""}`)
            : t("현재 제한 없음", "Currently off"), effect].filter(Boolean).join(" · ") : effect;
        return [text, uncertain || (reached(r) && !r.new_allowed) ? "warn" : ""];
    };

    // One short line under the name: state first, then the one fact that matters for it.
    const status = a => {
        const [label] = W.state(a.state, a.state_text);
        const waiting = QB.state.conversations.filter(c => c.account === a.id && c.waiting).length;
        const limited = a.windows.find(w => w.limited === a.state) || a.windows.find(w => w.limited);
        const extra = {in_use:crowdedAt(a) ? t(`대화 ${a.active_conversations}개로 몰림`, `${a.active_conversations} active, crowded`) : t(`대화 ${a.active_conversations}개`, `${a.active_conversations} active`),
            drain:a.active_conversations ? t(`하던 대화 ${a.active_conversations}개`, `${a.active_conversations} active`) : ""}[a.state];
        const name = ["quota", "reserve"].includes(a.state) && limited ? `${W.window(limited)} ${a.state === "quota" ? t("한도 소진","limit reached") : t("남겨 둘 양 도달","kept amount reached")}` : label;
        return [name, idle(a) && !a.login.ok ? t("다시 로그인 필요","sign in again") : "", a.pacing_until && new Date(a.pacing_until) > QB.now() ? t("요청 간격 조절 중","slowed down") : "", extra, waiting ? t(`${waiting}개 대기`, `${waiting} waiting`) : ""].filter(Boolean).join(" · ");
    };
    // Problems a person has to fix: what to press, or where to go when it cannot be fixed here.
    const relogin = a => () => QB.go({page:"accounts", account:a.id, add:"relogin"});
    const fix = a => {
        if (["relogin", "link_stale"].includes(a.state) && a.can.relogin) return {text:t("다시 로그인…","Sign in again…"), icon:"login", go:relogin(a)};
        if (a.state === "store_error") return {text:t("기록 폴더 열기","Open log folder"), icon:"folder", go:() => QB.run("open_file", {which:"logs"}, t("기록 폴더를 열었습니다.","Opened the log folder."))};
        if (["payment", "permission", "link_stale"].includes(a.state)) return {text:t("다시 확인","Check again"), icon:"refresh", go:() => QB.run("account", {id:a.id, operation:"refresh_usage"}, t("다시 확인했습니다.","Checked again."))};
        return null;
    };
    QB.needsYou = a => a.user_state === "active" && !!fix(a);
    const advice = a => ({relogin:t("다시 로그인하면 바로 쓸 수 있습니다.", "Sign in again to use it."),
        link_stale:a.can.relogin ? t("다시 로그인하면 바로 쓸 수 있습니다.", "Sign in again to use it.") : t("로그인을 관리하는 앱(CLIProxyAPI)에서 이 계정에 다시 로그인하세요.", "Sign in to this account again in the app that manages it (CLIProxyAPI)."),
        store_error:t("디스크 공간과 폴더 권한을 확인하세요. 자세한 내용은 기록 폴더에 있습니다.", "Check disk space and folder permissions. Details are in the log folder."),
        payment:t("서비스 사이트에서 결제 수단을 고친 뒤 ‘다시 확인’을 누르세요.", "Fix the payment method on the provider’s site, then choose Check again."),
        permission:t("조직 관리자에게 접근 권한을 확인한 뒤 ‘다시 확인’을 누르세요.", "Ask the organization’s admin about access, then choose Check again."),
        plan_without_claude_code:t("유료 요금제로 바꾸면 쓸 수 있습니다.", "It can be used on a paid plan."),
        auth:t("quota-baton이 로그인을 다시 확인하고 있습니다. 잠시 기다리세요.", "quota-baton is checking the sign-in again. Wait a moment.")})[a.state] || t("이 문제가 풀릴 때까지 요청을 보내지 않습니다.", "No requests are sent until this is resolved.");
    const accountState = (a, view) => {
        if (!view || !policyState(a)) return W.state(a.state, a.state_text);
        if (view.uncertain) return [t("확인 필요", "Check status"), "warn", "alert"];
        return W.state("reserve");
    };
    const chip = (a, view) => {
        const [label, kind, glyph] = accountState(a, view);
        return h("span.chip", {class:kind}, icon(glyph), label);
    };

    // What is true now, and what happens next. Written from facts only.
    const flexible = (a, w) => floor(a,w) > 0 && floor(a,w) < 100 && a.quota_policy?.[`soft_${w.reserve_field}`];
    const loginNeeded = () => t("다시 로그인할 때까지 사용량 확인 중지", "Usage checks stopped until you sign in again");
    QB.story = a => {
        const view = QB.reserveView(a);
        if (view && policyState(a)) return [view.help];
        const limited = a.windows.find(w => w.limited === a.state) || a.windows.find(w => w.limited);
        const when = a.state_until && fmt.whenLong(a.state_until);
        const waiting = QB.state.conversations.filter(c => c.account === a.id && c.waiting).length;
        const others = a.next_account
            ? t(`그때까지 새 대화는 ${QB.accountName(a.next_account)} 계정이 받습니다.`, `Until then, new conversations go to ${QB.accountName(a.next_account)}.`)
            : t("이어받을 계정이 없으면 그때까지 기다립니다.", "If no other account can take over, requests wait until then.");
        const stay = waiting ? t(` 대화 ${waiting}개는 옮기지 않고 초기화를 기다립니다.`, ` ${QB.count(waiting, "conversation")} ${waiting === 1 ? "stays" : "stay"} here and ${waiting === 1 ? "waits" : "wait"} for the reset.`) : "";
        const kept = a.windows.filter(w => floor(a,w) > 0);
        // contract C7.5: a conversation already here follows the rule for a genuine limit on that window.
        const ongoing = t("하던 대화는 5시간 한도면 대화마다 정한 대로 기다리거나 옮기고, 주간 한도면 옮길 계정을 찾습니다.", "Current conversations wait or switch at the 5-hour limit, as set for each, and look for another account at the weekly limit.");
        const stop = kept.some(w => flexible(a,w))
            ? t("유연 한도에 닿으면 사용 속도를 다시 확인합니다. 고정 한도에 닿으면 다음 요청부터 다른 계정을 찾습니다.", "At a flexible threshold, we check the pace again. At a fixed threshold, the next request needs another account.")
            : kept.length
            ? t(`남은 사용량이 ${kept.map(w => `${W.window(w)} ${floor(a,w)}%`).join(" 또는 ")}까지 줄면 새 대화는 다른 계정에서 시작합니다. ${ongoing}`,
                `When ${kept.map(w => `${floor(a,w)}% of the ${W.window(w).toLowerCase()} limit`).join(" or ")} is left, new conversations start on another account. ${ongoing}`)
            : a.credits?.allowed ? t("한도를 다 쓰면 허용한 유료 크레딧으로 이어 갑니다.", "When a limit is used up, it continues on the paid credits you allowed.")
            : t(`한도를 다 쓰면 새 대화는 다른 계정에서 시작합니다. ${ongoing} 받을 계정이 없으면 초기화를 기다립니다.`, `When a limit is used up, new conversations start on another account. ${ongoing} If no account can take them, they wait for the reset.`);
        switch (a.state) {
        case "in_use": return [t(`대화 ${a.active_conversations}개가 이 계정을 쓰고 있습니다.`, `${QB.count(a.active_conversations, "conversation")} ${a.active_conversations === 1 ? "is" : "are"} using this account.`), stop];
        case "ready": return [t("새 대화를 받을 수 있습니다.", "Ready for new conversations."), stop];
        case "quota": return !limited ? [t("한도를 다 썼습니다.", "Limit reached.")] : [t(`${W.window(limited)} 한도를 다 썼습니다. ${when}에 초기화됩니다.`, `The ${W.window(limited).toLowerCase()} limit is used up. It resets ${when}.`), others + stay];
        case "credits": return [t(`${limited ? W.window(limited) + " " : ""}한도를 다 써서, 허용한 유료 크레딧으로 이어 가고 있습니다.`, "The limit is used up, so it continues on the paid credits you allowed."),
            when ? t(`${when}에 초기화되면 다시 구독 사용량을 씁니다.`, `After the reset ${when}, it uses the subscription again.`) : ""];
        case "paused":
        case "paused-free": return [t("일시정지 중에는 대화를 배정하지 않고 한도 알림을 끕니다. 다음 요청부터 다른 계정이 대화를 이어받습니다.",
            "Pausing stops chat assignments and limit alerts. The next request moves each chat to another account."),
            a.login?.ok === false ? t("다시 로그인해야 사용량을 확인할 수 있습니다.", "Sign in again to resume usage checks.")
                : t("사용량은 계속 확인합니다. quota-baton에서 관리하는 로그인은 만료 전에 갱신을 시도합니다.",
                    "Usage checks continue. quota-baton still tries to renew sign-ins it manages before they expire.")];
        case "disabled": return [t("꺼져 있어 이 계정으로 요청을 보내지 않습니다.", "Off. No requests are sent with this account."), t("켜면 다시 씁니다. 로그인은 그대로 보관합니다.", "Turn it on to use it again. The sign-in is kept.")];
        case "drain": return [a.active_conversations ? t(`하던 대화 ${a.active_conversations}개만 계속합니다. 새 대화는 받지 않습니다.`, `${QB.count(a.active_conversations, "current conversation")} can continue. No new ones start here.`)
            : t("새 대화를 받지 않습니다.", "No new conversations start here."), t("아래 ‘새 대화 받기’를 켜면 다시 받습니다.", "Turn on “Take new conversations” below to change this.")];
        case "relogin": case "link_stale": return [t("로그인이 만료되었거나 거절되어 요청을 보내지 않습니다.", "The sign-in expired or was refused, so no requests are sent."), advice(a)];
        default: return [t(`${W.state(a.state, a.state_text)[0]}: 이 계정으로 요청을 보내지 않습니다.`, `${W.state(a.state, a.state_text)[0]}: no requests are sent with this account.`), advice(a)];
        }
    };
    // 코어의 0% 예상 시각을 현재 적용 중인 기준에 닿는 시각으로 환산한다.
    const stopAt = (a,w) => {
        const f = w.forecast;
        if (w.stale || w.limited || f?.outcome !== "runs_out" || !f.exhaustion_at) return null;
        const end = reserveUntil(a);
        const guard = end > 0 && a.credits?.guard && !floor(a,w);
        const reserve = guard ? 1 : floor(a,w);
        const keep = reserve > 0 && reserve < w.remaining_pct ? reserve : 0;
        const now = QB.now();
        const at = now + (new Date(f.exhaustion_at) - now) * (w.remaining_pct - keep) / w.remaining_pct;
        if (included(a,w.reserve_field) && at > end * 1000) return null;
        return {window:w, kept:keep > 0, guard, at:new Date(at).toISOString()};
    };
    const forecast = (a, w, off) => {
        if (w.reset_pending) return t("초기화 확인 중", "Checking reset");
        if (w.stale) return t(`${fmt.ago(w.observed_at)} 확인`, `checked ${fmt.ago(w.observed_at)}`);
        const f = w.forecast;
        if (!f || w.limited || off) return "";
        const stop = stopAt(a,w);
        if (!stop && included(a,w.reserve_field) && f.outcome === "runs_out")
            return t("예약분 사용 종료 후 계정 정책 적용", "Account rules resume when reserve use ends");
        if (stop?.guard) return [icon("shield"), t(`${fmt.whenLong(stop.at)}쯤 크레딧 보호선 1%에 닿음`, `Reaches the 1% credit guard around ${fmt.whenLong(stop.at)}`)];
        if (stop?.kept) return [icon("shield"), t(`${fmt.whenLong(stop.at)}쯤 남겨 둘 양에 닿음`, `reaches the kept amount around ${fmt.whenLong(stop.at)}`)];
        if (f.line) return f.line;
        return f.outcome === "runs_out" ? [icon("clock"), t(`${fmt.whenLong(f.exhaustion_at)}쯤 0%`, `0% around ${fmt.whenLong(f.exhaustion_at)}`)] : w.reset_at ? [icon("check"), t("초기화까지 충분", "lasts until the reset")] : "";
    };

    /* ---------- left: the list ---------- */
    const cell = (a, w, history) => h("span.cell", null,
        h("span.nums", null, h("b", {class:w.limited === "quota" ? "zero" : ""}, say(w)), w.reset_at && h("small", {title:t(`${fmt.whenLong(w.reset_at)} 초기화`, `Resets ${fmt.whenLong(w.reset_at)}`)}, icon("refresh"), h("span.sr", null, t("초기화 ","resets ")), fmt.soon(w.reset_at))),
        QB.bar(a, w, "", false),
        w.scope === "account" && QB.windowPaceLabel(QB.windowPace(a, w, history)));
    // The icon and the bars already say in use, ready, paused and used up. Words are left for the rest.
    const loud = a => ["in_use", "ready", "paused", "disabled", "quota"].includes(a.state) ? (idle(a) && !a.login.ok ? t("다시 로그인 필요","Sign in again") : "")
        : a.state === "reserve" ? t("남겨 둘 양 도달","Kept amount reached") : W.state(a.state, a.state_text)[0];
    const counts = a => {
        const waiting = QB.state.conversations.filter(c => c.account === a.id && c.waiting).length;
        const crowded = crowdedAt(a);
        return [a.active_conversations > 0 && h("span.count", {class:crowded ? "crowded" : "", title:crowded ? t(`대화 ${a.active_conversations}개로 몰림`, `${a.active_conversations} active, crowded`) : t(`대화 ${a.active_conversations}개`, `${a.active_conversations} active`)}, icon("chat"), String(a.active_conversations)),
            waiting > 0 && h("span.count", {title:t(`대화 ${waiting}개가 초기화를 기다림`, `${waiting} waiting for the reset`)}, icon("hourglass"), String(waiting))];
    };
    const listRow = (a, selected, history) => {
        const view = QB.reserveView(a);
        const [, kind, glyph] = accountState(a, view);
        const [five, week] = QB.mainWindows(a);
        const text = view?.line || loud(a);
        const hint = view?.help || status(a);
        const conflict = a.provider === "codex" && QB.codexPace?.priority(a);
        if (a.pace_uses_reserve) QB.codexPace?.watch(reserveUntil(a));
        return h("button.acct", {type:"button", "data-key":`acct:${a.id}`, "aria-current":a.id === selected ? "true" : undefined, class:idle(a) ? "idle" : "", onclick:() => QB.go({page:"accounts", account:a.id})},
            h("span.dot", {class:kind, title:hint}, icon(glyph), h("span.sr", null, `${hint} `)),
            h("span.who", null, h("span.whoname", null, QB.name(a.name), counts(a)), conflict && h("small.say", {title:conflict}, conflict), text && h("small", {class:`say ${kind}`, title:hint, "aria-hidden":"true"}, text)),
            five ? cell(a, five, history) : h("span.cell"), week ? cell(a, week, history) : h("span.cell"));
    };
    const keyRow = (k, selected) => {
        const [text, kind] = QB.keyState(k);
        return h("button.acct.keyrow", {type:"button", "data-key":`key:${k.id}`, "aria-current":k.id === selected ? "true" : undefined, class:k.enabled ? "" : "idle",
            onclick:() => QB.go({page:"accounts", key:k.id})},
            h("span.dot", {class:kind}, icon("key")), h("span.who", null, h("span.name", null, h("b", null, k.label)), h("small", null, text)),
            h("span.spend", null, k.effective_daily ? [h("b", null, QB.money(k.daily_spent || 0)), h("small", {title:t("오늘 쓴 돈 / 하루 한도","Spent today / daily limit")}, ` / ${QB.money(k.effective_daily)}`)]
                : h("small", null, "—")));
    };
    const list = (state, route, history) => {
        const group = p => {
            const items = QB.accountsForDisplay(state, p.provider);
            return [h("div.ghead", null, h("h2", null, QB.providerMark(p.provider), h("span", {"aria-hidden":"true"}, W.provider(p.provider))), h("span", {title:p.usable === null ? t("사용 가능한 수 확인 전","Not known yet") : t(`${p.total}개 중 ${p.usable}개 사용 가능`, `${p.usable} of ${p.total} available`)}, h("b", null, p.usable === null ? "?" : String(p.usable)), `/${p.total}`, h("small", null, t(" 사용 가능", " available"))),
                h("span.col", null, t("5시간 남음", "5-hour left")), h("span.col", null, t("주간 남음", "Weekly left"))), items.map(a => listRow(a, route.account, history))];
        };
        return h("nav.list", {"aria-label":t("계정 목록","Accounts"), onkeydown:e => {
                if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
                const rows = [...e.currentTarget.querySelectorAll(".acct")];
                const next = rows[rows.indexOf(document.activeElement) + (e.key === "ArrowDown" ? 1 : -1)];
                if (next) { e.preventDefault(); next.focus(); }
            }},
            h("div.tools", null,
                h("button.acct.sum", {type:"button", "data-key":"acct:all", "aria-current":!route.account && !route.key && !route.add ? "true" : undefined, onclick:() => QB.go({page:"accounts", summary:true})},
                    t("전체 요약", "Summary")),
                h("p.legend.bars", null, h("span", null, h("i.lg.pace", {"aria-hidden":"true"}), t("고르게 썼다면", "even use")), h("span", null, h("i.lg.kept", {"aria-hidden":"true"}), t("남겨 둘 양", "kept"))),
                button(t("계정 추가","Add account"), () => QB.go({page:"accounts", add:"subscription"}), {icon:"plus", key:"add"})),
            state.providers.filter(p => p.total).map(group),
            h("div.ghead", null, h("h2", null, t("Claude API 키", "Claude API keys")), h("span", null, t("구독으로 처리할 수 없을 때만 · 쓴 만큼 요금", "Only when no subscription can serve · pay per use")),
                button(t("키 추가","Add key"), () => QB.go({page:"accounts", add:"key"}), {icon:"plus", key:"addkey", kind:"small"})),
            state.keys.map(k => keyRow(k, route.key)));
    };

    /* ---------- right: one account ---------- */
    // 일시정지 해제와 예약 기준 해제는 별개다. 저장 전 화면이 아닌 응답에서 상태를 읽는다.
    const accountNotice = (current, done) => {
        if (!current) return QB.notice(t("변경했습니다. 현재 계정 상태는 확인하지 못했습니다.", "Change saved. The current account status is unavailable."));
        const view = QB.reserveView(current);
        QB.notice([done, view?.line && (view.other && !policyState(current) ? view.other : view.headline)].filter(Boolean).join(" "));
    };
    const resume = async a => {
        const reply = await QB.run("account", {id:a.id, operation:"resume"});
        if (!reply) return;
        const current = reply.state?.accounts.find(x => x.id === a.id);
        accountNotice(current, ["ready", "in_use"].includes(current?.state)
            ? t("계정을 다시 시작했습니다.", "Account resumed.") : t("일시정지를 해제했습니다.", "Account unpaused."));
    };
    const pendingKeeps = new Map();
    const legend = (a, rare) => {
        const has = {kept:a.windows.some(w => floor(a,w)), pace:a.windows.some(w => w.pace_pct !== null && !w.stale), credit:a.windows.some(w => w.expiry_marks.length), goal:a.windows.some(w => w.goal_pct !== null)};
        const one = (cls, text) => h("span", null, h("i", {class:`lg ${cls}`, "aria-hidden":"true"}), text);
        return h("span.legend", null, !rare && has.kept && one("kept", W.keep()), !rare && has.pace && one("pace", t("고르게 썼다면 지금", "even use would leave")),
            has.credit && one("credit", t("리셋권 만료까지 고르게", "even use to a reset credit’s expiry")), has.goal && one("goal", t("직접 정한 목표", "your own goal")));
    };
    // 막대의 유효 기준은 일시적으로 0일 수 있다. 편집과 저장에는 계정 원래 값을 쓴다.
    QB.reserveInputs = a => ({
        "5h":String(a.reserve_5h), "7d":String(a.reserve_7d),
        soft_5h:a.quota_policy?.soft_5h ?? (a.reserve_5h === 0),
        soft_7d:a.quota_policy?.soft_7d ?? (a.reserve_7d === 0)
    });
    const usage = (a, history) => {
        const key = `keep:${a.id}`;
        // Before the first reading there are no rows, but the amount to keep can already be set.
        const rows = [...a.windows, ...["5h", "7d"].filter(f => !a.windows.some(w => w.reserve_field === f) && (!a.windows.some(w => w.reserve_field) || a[`reserve_${f}`]))
            .map(f => ({name:f, reserve_field:f, reserve_pct:included(a,f) ? 0 : a[`reserve_${f}`], remaining_pct:null, reset_at:null, unread:true, goal_pct:null, expiry_marks:[], pace_pct:null}))];
        const mine = rows.filter(w => w.reserve_field);
        const policy = a.quota_policy;
        const until = policy?.boost_until || 0;
        const local = new Date(until * 1000);
        const saved = {
            ...QB.reserveInputs(a),
            existing:policy?.boost_existing ?? false,
            boost:policy?.boost_expiry ? "expiry" : until * 1000 > Date.now() ? "manual" : "off",
            date:until ? new Date(local.getTime() - local.getTimezoneOffset() * 60000).toISOString().slice(0,16) : ""
        };
        const draft = () => QB.drafts.get(key) || saved;
        const update = (values, redraw = true) => {
            const next = {...draft(), ...values};
            if (!pendingKeeps.has(key) && Object.keys(saved).every(k => next[k] === saved[k])) QB.drafts.delete(key);
            else QB.drafts.set(key, next);
            if (redraw) QB.redraw(); else refresh();
        };
        const deadline = () => Date.parse(draft().date);
        const invalidDate = () => draft().boost === "manual" &&
            !(deadline() > Date.now() && deadline() <= Date.now() + 366 * 86400000);
        const valid = v => /^\d{1,3}$/.test(v) && Number(v) <= 100;
        const effect = w => {
            const v = draft()[w.reserve_field];
            if (!valid(v)) return [t("0에서 100 사이의 정수를 입력하세요.", "Enter a whole number from 0 to 100."), "bad"];
            const soft = `soft_${w.reserve_field}`;
            return QB.reserveEffect(a, w, Number(v) !== Number(saved[w.reserve_field]) || draft()[soft] !== saved[soft]);
        };
        const notes = {};
        const foot = h("div.savebar", {hidden:!QB.drafts.has(key)});
        const refresh = () => {
            for (const w of mine) { const [text, kind] = effect(w); notes[w.name].textContent = text; notes[w.name].className = `effect ${kind}`; }
            const bad = mine.some(w => !valid(draft()[w.reserve_field])) || invalidDate();
            if (dateHint) dateHint.hidden = !invalidDate();
            foot.hidden = !QB.drafts.has(key);
            save.disabled = bad;
        };
        const input = w => (e => {
            update({[w.reserve_field]:e.target.value.trim()}, false);
            e.target.setAttribute("aria-invalid", String(!valid(draft()[w.reserve_field])));
        });
        const save = button(t("저장","Save"), async () => {
            const d = draft();
            if (invalidDate()) return refresh();
            const quota_policy = {boost_existing:d.boost !== "off" && d.existing, soft_5h:d.soft_5h, soft_7d:d.soft_7d, boost_expiry:d.boost === "expiry",
                boost_until:d.boost === "manual" ? Math.floor(deadline() / 1000) : 0};
            // A limit with no row here keeps its saved number.
            const values = {reserve_5h:Number(d["5h"] ?? a.reserve_5h), reserve_7d:Number(d["7d"] ?? a.reserve_7d)};
            // 저장 중 새로 입력한 값은 직전 응답이 지우면 안 된다. 원래 값으로 수정한 경우도 포함한다.
            pendingKeeps.set(key, (pendingKeeps.get(key) || 0) + 1);
            try {
                const reply = await QB.run("reserve", {id:a.id, ...values, quota_policy}, null, {draft:key});
                if (!reply) return;
                const current = reply.state?.accounts.find(x => x.id === a.id);
                const newer = QB.drafts.has(key) && QB.drafts.get(key) !== d;
                if (!newer) QB.drafts.delete(key);
                else if (current?.reserve_5h === values.reserve_5h && current.reserve_7d === values.reserve_7d &&
                    Object.keys(quota_policy).every(k => current.quota_policy?.[k] === quota_policy[k])) QB.drafts.mark(key);
                QB.redraw();
                accountNotice(current, newer
                    ? t("이전 값을 저장했습니다. 새 입력은 아직 저장되지 않았습니다.", "Previous values saved. Your latest edits are unsaved.")
                    : t("한도와 배정 설정을 저장했습니다.", "Limits and assignment saved."));
            } finally {
                const left = pendingKeeps.get(key) - 1;
                if (left) pendingKeeps.set(key, left); else pendingKeeps.delete(key);
            }
        }, {kind:"primary", key:"keep:save"});
        foot.append(h("span", null, t("저장하지 않은 변경", "Unsaved change")), button(t("되돌리기","Undo"), () => { QB.drafts.delete(key); QB.redraw(); }, {key:"keep:undo"}), save);
        const [more, moreText] = QB.info(t("한도 막대","Limit bars"), [legend(a), h("span", null, t("유연은 현재 속도의 두 배로 써도 초기화 전에 다 쓰기 어려울 때 남겨 둔 양을 일부 사용합니다. 속도가 불확실하면 지킵니다. 고정은 설정한 비율에 닿으면 다음 요청부터 차단합니다. 이미 보낸 요청은 끝까지 처리합니다. 0%는 제한 없음, 100%는 항상 차단입니다.", "Flexible can use part of your reserve if even twice the current pace would leave quota unused at reset. Uncertain estimates keep the reserve intact. Fixed stops new requests at the threshold. Requests in progress finish. 0% disables the limit and 100% always blocks use."))]);
        const mode = w => {
            const field = `soft_${w.reserve_field}`;
            const options = QB.choices(`${W.window(w)} ${W.keep()}`, [["soft",t("유연","Flexible")],["hard",t("고정","Fixed")]],
                draft()[field] ? "soft" : "hard", v => update({[field]:v === "soft"}), {key:`mode:${w.reserve_field}`});
            const tips = [
                t("지금의 두 배 속도로도 초기화 전에 다 쓰기 어려울 때만 남겨 둔 양을 씁니다. 속도가 불확실하면 남겨 둡니다.", "Use the reserve only if even twice the current pace would leave quota at reset. Keep it if the pace is uncertain."),
                t("설정한 비율에 닿으면 이 계정에 다음 요청을 보내지 않습니다.", "Stop sending new requests to this account at the threshold.")
            ];
            options.querySelectorAll("button").forEach((item, index) => {
                const id = field + "-tip-" + index;
                item.setAttribute("aria-label", item.textContent);
                item.setAttribute("aria-describedby", id);
                const tip = h("span.mode-tip", {id, role:"tooltip"}, tips[index]);
                item.append(tip);
                const place = () => {
                    item.classList.remove("dismissed");
                    const box = item.getBoundingClientRect();
                    tip.classList.toggle("above", box.bottom + tip.offsetHeight + 10 > innerHeight && box.top > tip.offsetHeight + 10);
                };
                item.addEventListener("pointerenter", place);
                item.addEventListener("focus", place);
                item.addEventListener("keydown", e => {
                    if (e.key === "Escape") item.classList.add("dismissed");
                });
            });
            return options;
        };
        const choices = [["off",t("지정 안 함","Not set")],["manual",t("시각 지정","Set time")]];
        if (a.provider === "codex") choices.push(["expiry",t("리셋권 만료","Credit expiry")]);
        const dateHint = h("small.effect.bad", {role:"status"}, t("앞으로 1년 이내의 시각을 입력하세요.", "Choose a future time within a year."));
        const target = QB.creditDeadline(a, QB.now());
        const shared = QB.sharedReset(QB.state, a.provider);
        const boost = h("div.boost", null,
            h("div.boostrow", null, h("strong", null, t("우선 배정","Assignment priority")),
                QB.choices(t("우선 배정","Priority"), choices, draft().boost, v => update({boost:v}), {key:"boost", wrap:true})),
            draft().boost === "manual" && h("label.boostrow", null, t("마감 시각 · 이 PC 기준","Deadline · local time"),
                h("input", {type:"datetime-local", "data-key":"boost:date", value:draft().date, oninput:e => update({date:e.target.value})})),
            dateHint,
            shared > QB.now() && Number.isFinite(new Date(shared).getTime()) &&
                h("small.shared-time", null, (() => {
                    const own = draft().boost === "manual" ? deadline() : draft().boost === "expiry" ? target : 0;
                    const when = fmt.whenLong(new Date(shared).toISOString());
                    return own > QB.now() && own < shared
                        ? t(`공통 초기화 시각(${when})보다 이른 계정별 마감을 적용합니다.`, `Account time takes priority before the shared reset at ${when}.`)
                        : t(`새 대화에는 ${W.provider(a.provider)} 공통 초기화 예정 시각 ${when}을 적용합니다.`, `New conversations use the planned ${W.provider(a.provider)} reset at ${when}.`);
                })()),
            draft().boost !== "off" && h("small", null, draft().boost === "expiry"
                ? [target > QB.now()
                    ? t(`${fmt.whenLong(new Date(target).toISOString())}까지 · 리셋권 만료 5분 전`, `Until ${fmt.whenLong(new Date(target).toISOString())} · 5 minutes before expiry`)
                    : t("만료까지 5분 넘게 남은 리셋권이 있어야 합니다.", "A verified reset credit must have more than 5 minutes left."),
                    t(" 그때까지 다 쓰기 어려울 때 우선 배정합니다. 리셋권은 사용하지 않습니다.", " Prioritize only if quota would go unused. This does not redeem a credit.")]
                : t("마감까지 다 쓰기 어려울 때 우선 배정합니다. 가장 먼저 한도에 닿을 것으로 보이면 새 대화는 다른 계정으로 보냅니다.", "Prioritize this account if it would have quota left at the deadline. If it’s on track to run out first, send new chats to another account.")),
            draft().boost !== "off" && h("div.boostrow", null, t("기존 대화도 순차 이동","Include existing chats"),
                QB.toggle(t("기존 대화도 순차 이동","Include existing chats"), draft().existing,
                    existing => update({existing}), {key:"boost:existing"})),
            draft().boost !== "off" && draft().existing && h("small", null,
                t("개별 마감이 우선일 때만 다음 요청부터 이동을 검토합니다. 문맥을 다시 보내 사용량이 늘 수 있습니다. 별도 지정이 없으면 동시 대화 기준을 일시적으로 32개 이상으로 높입니다.", "Eligible chats can switch on their next request only when the account deadline takes priority. Resending context may increase usage. The shared spread threshold rises to at least 32 unless you set an account override.")),
            Number.isFinite(a.capacity_tokens) && h("small", null, t(`남은 사용량 추정치 · 입력 토큰 약 ${a.capacity_tokens.toLocaleString()}개`, `Estimated room · about ${a.capacity_tokens.toLocaleString()} input tokens`)));
        const end = connected() ? reserveUntil(a) : 0;
        const table = h("div.limits", {role:"table", "aria-label":t("남은 사용량과 남겨 둘 양", "Usage left and kept amount")},
            h("div.lrow.lhead", {role:"row"}, h("span", {role:"columnheader"}, h("span.sr", null, t("한도","Limit"))), h("span", {role:"columnheader"}, t("남은 사용량","Usage left"), more), h("span", {role:"columnheader"}, icon("shield"), end ? t("저장한 비율","Saved reserve") : W.keep())),
            rows.map(w => h("div.lrow", {role:"row"},
                h("span.lname", {role:"rowheader"}, W.window(w)),
                h("div.left", {role:"cell"}, h("div.nums", null, h("b", {class:w.limited === "quota" ? "zero" : ""}, say(w)),
                        !w.reset_pending && h("span.when", {title:t("초기화","Resets")}, w.reset_at ? [icon("refresh"), h("span.sr", null, t("초기화 ","resets ")), fmt.whenLong(w.reset_at)] : w.remaining_pct === null ? "" : t("시작 전", "not started"))),
                    QB.bar(a, w, "big"), h("small", {class:w.forecast?.outcome === "runs_out" && !w.limited ? "soon" : ""}, forecast(a, w, idle(a)))),
                h("div.keepin", {role:"cell"}, w.reserve_field && QB.number(`keep:${a.id}:${w.name}`, draft()[w.reserve_field], {label:`${W.window(w)} ${W.keep()}`, oninput:input(w), describedby:`eff-${w.name}`}),
                    w.reserve_field && mode(w),
                    w.reserve_field && (notes[w.name] = h("small.effect", {id:`eff-${w.name}`, "aria-live":"polite"}))))));
        refresh();
        for (const m of a.model_windows || []) table.append(h("div.lrow.model", {role:"row"}, h("span.lname", {role:"rowheader"}, m.label), h("div.left", {role:"cell"}, h("div.nums", null, h("b", null, say(m)), h("span.when", null, [icon("refresh"), h("span.sr", null, t("초기화 ","resets ")), fmt.whenLong(m.reset_at)]))), h("span", {role:"cell"})));
        return h("section.sec.first", null, QB.accountPace(a, history),
            end > 0 && h("p.note", null, t(`${fmt.whenLong(new Date(end*1000))}까지 예약분도 쓸 수 있습니다. 이후에는 아래 유연·고정 비율을 다시 적용합니다. 100% 차단은 유지됩니다.`,
                `Reserves are included until ${fmt.whenLong(new Date(end*1000))}. The flexible and fixed rules below then resume. 100% blocks stay in effect.`)),
            moreText, table, a.windows.some(w => w.expiry_marks.length || w.goal_pct !== null) && h("p.marks", null, legend(a, true)), boost, foot, speedControl(a));
    };
    const savingSpeeds = new Set();
    const speedControl = a => {
        if (a.provider !== "codex" || !a.speed_supported) return null;
        const key = `speed:${a.id}`;
        const pace = QB.codexPace;
        const shared = pace.policy(a);
        const active = pace.active(a.speed);
        pace.watch(active?.until);
        const mode = active?.mode ?? "cli";
        const until = active ? active.until * 1000 : QB.sharedReset(QB.state, "codex");
        const local = new Date(until);
        const date = until > QB.now() && Number.isFinite(local.getTime())
            ? new Date(until - local.getTimezoneOffset() * 60000).toISOString().slice(0,16) : "";
        const saved = {mode, date};
        const draft = () => QB.drafts.get(key) ?? saved;
        const set = values => {
            const next = {...draft(), ...values};
            if (next.mode === mode && (mode === "cli" || date === next.date)) QB.drafts.delete(key);
            else QB.drafts.set(key, next);
            QB.redraw();
        };
        const label = t("응답 속도", "Response speed");
        const fallback = shared ? pace.modeName(shared.mode) : t("CLI 설정","Follow CLI");
        const items = [["cli",fallback],["standard",t("표준","Standard")],["fast","Fast"]];
        const editing = QB.drafts.has(key);
        const saving = savingSpeeds.has(key);
        const valid = () => draft().mode === "cli" || Date.parse(draft().date) > QB.now();
        const save = async () => {
            if (!valid() || savingSpeeds.has(key)) return QB.redraw();
            const d = draft();
            const speed = d.mode === "cli" ? null : {mode:d.mode, until:Math.floor(Date.parse(d.date) / 1000)};
            savingSpeeds.add(key);
            QB.redraw();
            const reply = await QB.run("account_speed", {id:a.id, speed}, null, {draft:key});
            savingSpeeds.delete(key);
            if (!reply) return QB.redraw();
            const changed = reply.state?.accounts.find(row => row.id === a.id);
            if (!changed?.speed_supported || (changed.speed?.mode ?? "cli") !== d.mode || changed.speed?.until !== speed?.until) {
                QB.redraw();
                QB.notice(t("적용된 속도를 확인하지 못했습니다.", "Could not verify the active speed."), "bad");
                return;
            }
            if (QB.drafts.get(key) === d) QB.drafts.delete(key);
            else if (QB.drafts.has(key)) QB.drafts.mark(key);
            QB.redraw();
            const global = pace.policy(changed);
            QB.notice(speed && pace.held(changed) ? pace.overrideNote(changed, speed)
                : speed && global && !global.account_first
                ? t("고정을 저장했습니다. 지금은 전역 설정이 우선합니다.", "Override saved. Global control currently takes priority.")
                : t("이 계정의 다음 요청부터 적용됩니다.", "Applies to the next request on this account."));
        };
        return h("div.boost.speed-control", null,
            h("div.boostrow", null, h("strong", null, label), pace.link(a)),
            h("div.boostrow", null, t("이 계정만 고정","Account override"),
                QB.choices(label, items, draft().mode, next => set({mode:next}), {key:"speed", wrap:true})),
            editing && h("small", null, t("현재 설정 · ", "Current setting · "), pace.priority(a) || items.find(([id]) => id === mode)[1],
                active && !pace.priority(a) && " · " + fmt.whenLong(new Date(active.until * 1000).toISOString())),
            draft().mode !== "cli" && h("label.boostrow", null, t("고정 종료 · 이 PC 기준", "Override ends · local time"),
                h("input", {type:"datetime-local", "data-key":"speed:date", value:draft().date, oninput:e => set({date:e.target.value})})),
            draft().mode !== "cli" && valid() && h("small", null,
                pace.overrideNote(a, {mode:draft().mode, until:Date.parse(draft().date) / 1000})),
            draft().mode === "fast" && h("small", null, t("사용량이 더 빨리 줄 수 있습니다. Fast로 요청해도 실제 가속은 보장되지 않습니다.", "May use quota faster. A Fast request does not guarantee a faster response.")),
            pace.target(a) && a.pace_status !== "manual" && h("small", null, pace.last(a)),
            !valid() && h("small.effect.bad", {role:"status"}, t("현재보다 늦은 시각을 지정하세요.", "Choose a future time.")),
            editing && h("div.inline", null,
                button(t("취소","Cancel"), () => { QB.drafts.delete(key); QB.redraw(); }, {key:"speed:cancel", disabled:saving}),
                button(saving ? t("저장 중…","Saving…") : t("속도 적용","Apply speed"), save, {key:"speed:save", kind:"primary", disabled:saving || !valid()})));
    };
    const newWork = a => {
        const key = `spread:${a.id}`;
        const all = QB.state.settings.spread_threshold;
        const running = a.effective_spread_threshold;
        const open = QB.drafts.has(key) || a.spread_threshold !== null;
        const value = QB.drafts.get(key) ?? String(a.spread_threshold ?? all);
        const save = button(t("저장","Save"), async () => {
            const n = QB.drafts.get(key) ?? value;
            if (!/^[1-9]\d{0,2}$/.test(n)) return QB.notice(t("1 이상의 정수를 입력하세요.", "Enter a whole number, 1 or more."), "bad");
            if (await QB.run("account_spread", {id:a.id, spread_threshold:Number(n)}, t("저장했습니다.", "Saved."), {draft:key})) { QB.drafts.delete(key); QB.redraw(); }
        }, {kind:"primary", key:"spread:save"});
        save.hidden = !QB.drafts.has(key);
        return QB.section([t("새 대화", "New conversations")],
            QB.row([icon("chatplus"), t("새 대화 받기", "Take new conversations")], QB.toggle(t("새 대화 받기", "Take new conversations"), !a.drain, async on => {
                const reply = await QB.run("account", {id:a.id, operation:on ? "undrain" : "drain"});
                if (reply) accountNotice(reply.state?.accounts.find(x => x.id === a.id),
                    on ? t("새 대화 받기를 켰습니다.", "New assignments enabled.") : t("새 대화 받기를 껐습니다.", "New assignments disabled."));
            }, {key:"drain"}), a.login.ok === false ? loginNeeded() : t("끄면 새 대화만 받지 않습니다. 기존 대화와 사용량 확인은 계속되며, quota-baton에서 관리하는 로그인은 만료 전에 갱신을 시도합니다. 남겨 둘 양과 계정 상태에 따른 제한은 유지됩니다.",
                "Turning this off stops new chats. Existing chats and usage checks continue. quota-baton still tries to renew sign-ins it manages before expiry. Reserve and account rules still apply.")),
            QB.row([icon("layers"), t("동시에 맡길 대화 수", "Conversations at once")], h("div.inline", null,
                QB.choices(t("동시에 맡길 대화 수", "Conversations at once"), [["all", t(`공통 (${all}개)`, `Shared (${all})`)], ["own", t("따로 정하기", "Own number")]], open ? "own" : "all", async v => {
                    if (v === "own") { QB.drafts.set(key, String(a.spread_threshold ?? all)); QB.redraw(); document.getElementById(`spread:${a.id}`)?.focus(); return; }
                    QB.drafts.delete(key);
                    if (a.spread_threshold === null) return QB.redraw();
                    QB.run("account_spread", {id:a.id, spread_threshold:null}, t("모든 계정과 같은 값을 씁니다.", "Uses the same number as all accounts."));
                }, {key:"spread"}),
                open && QB.number(`spread:${a.id}`, value, {unit:t("개",""), label:t("이 계정에 동시에 맡길 대화 수", "Conversations at once on this account"), oninput:e => {
                    const v = e.target.value.trim(); if (v === String(a.spread_threshold)) QB.drafts.delete(key); else QB.drafts.set(key, v); save.hidden = !QB.drafts.has(key); }}), save,
                running !== null && running !== undefined && running !== (a.spread_threshold ?? all) && h("small.badtext", null, t(`실행 중인 값 ${running}`, `running with ${running}`))),
                t("이만큼 차면 새 대화를 여유 있는 다른 계정에 먼저 맡깁니다. 막는 한도는 아닙니다.", "Once this many are running, new conversations prefer an account with room. It is not a hard cap.")));
    };
    const creditFlip = a => async on => {
            const c = a.credits;
            if (on && !await QB.ask({title:t("이 계정의 유료 크레딧을 쓸까요?", "Use this account’s paid credits?"), confirm:t("유료 크레딧 사용", "Use paid credits"),
                body:[h("p.target", null, "Codex ", QB.name(a.name)), h("p", null, t("한도를 다 쓴 뒤에도 하던 대화와 새 대화가 크레딧으로 이어집니다. 크레딧은 실제 비용이 드는 잔액입니다.", "After the limit is used up, current and new conversations continue on credits. Credits are a balance that costs real money.")),
                    h("p", null, t(`현재 남은 크레딧: ${c.unlimited ? "무제한" : c.balance === null ? "확인 전" : fmt.num(c.balance)}. 끌 때까지 계속 적용됩니다.`, `Credits left: ${c.unlimited ? "unlimited" : c.balance === null ? "not checked" : fmt.num(c.balance)}. This stays on until you turn it off.`))], acknowledge:t("이해했습니다", "I understand")})) return;
            QB.run("account", {id:a.id, operation:on ? "credits_on" : "credits_off", accept_paid:on || undefined}, on ? t("한도를 다 쓰면 크레딧을 씁니다.", "Credits are used once the limit is reached.") : t("크레딧을 쓰지 않습니다.", "Credits are not used."));
    };
    const credits = a => {
        const c = a.credits;
        if (!c) return null;
        const flip = creditFlip(a);
        return QB.section([t("유료 크레딧", "Paid credits")],
            QB.row([icon("coins"), t("한도를 다 쓰면 크레딧 사용", "Use credits after the limit")], QB.toggle(t("한도를 다 쓰면 크레딧 사용", "Use credits after the limit"), c.allowed, flip, {key:"credits"}),
                c.allowed ? t("한도를 다 쓴 뒤 크레딧으로 이어 갑니다.", "Continues on credits after the limit.") : t("꺼져 있어 크레딧을 쓰지 않습니다. 한도를 다 쓰면 다른 계정을 씁니다.", "Off, so credits are protected. After the limit another account is used.")),
            QB.row([icon("wallet"), t("남은 크레딧", "Credits left")], h("span", null, h("b", null, c.unlimited ? t("무제한","Unlimited") : c.balance === null ? t("확인 전","Not checked") : fmt.num(c.balance)), c.per_hour ? t(` · 시간당 약 ${c.per_hour} 사용`, ` · about ${c.per_hour} an hour`) : "")));
    };
    const consent = () => t("동의합니다", "I agree");
    const resets = a => {
        const r = a.reset;
        if (!r || r.state === "unsupported") return null;
        const check = button(t("리셋권 확인", "Check reset credits"), () => QB.run("reset_refresh", {id:a.id}, t("리셋권을 확인했습니다. 쓰지는 않았습니다.", "Checked. No credit was used.")), {key:"reset:check", icon:"refresh"});
        if (r.state === "unknown" || r.count === null || r.count === undefined) return QB.section([t("리셋권", "Reset credits")], QB.row([icon("ticket"), t("보유", "Held")], h("div.inline", null, h("span", null, t("확인 전","Not checked")), check), t("확인만으로는 쓰지 않습니다.", "Checking never uses one.")));
        if (r.unknown) return QB.section(t("리셋권", "Reset credits"), h("p.warnbox", null, t("마지막 리셋권을 썼는지 아직 확인되지 않았습니다. 확인하기 전에는 다시 쓸 수 없습니다.", "It is not known yet whether the last credit was used. Check before using another.")), QB.row([icon("ticket"), t("보유", "Held")], check));
        // The host prepares what would happen (which credit, what it changes). Nothing is used before the phrase.
        const use = async grant => {
            const r1 = await QB.run("reset_preview", {id:a.id, grant_id:grant}, "");
            if (!r1) return;
            if (r1.choices) {
                let pick = (r1.choices.find(x => x.recommended && x.usable) || r1.choices.find(x => x.usable))?.id;
                if (!pick) return QB.notice(QB.errorText("reset_refused"), "bad");
                const ok = await QB.ask({title:t("어느 리셋권을 쓸까요?", "Which reset credit?"), confirm:t("다음","Next"), body:r1.choices.map(x => h("label.ack", null, h("input", {type:"radio", name:"grant", value:x.id, checked:x.id === pick, disabled:!x.usable, onchange:() => { pick = x.id; }}),
                    h("span", null, h("b", null, x.label), x.recommended && t(" · 추천"," · recommended"), h("br"), h("small.muted", null, x.detail))))});
                return ok ? use(pick) : undefined;
            }
            const p = r1.preview;
            const answer = await QB.ask({title:p.title, confirm:t("리셋권 1개 사용", "Use one reset credit"), danger:true, phrase:consent(),
                body:[h("p.target", null, `${W.provider(a.provider)} `, QB.name(a.name)), p.body.split("\n").map(x => h("p", null, x)), h("p", null, t("쓴 리셋권은 되돌릴 수 없습니다.", "A used credit cannot be restored."))]});
            if (answer) QB.run("reset_use", {id:a.id, preview_token:p.token, phrase:answer}, t("리셋권 1개를 써서 한도를 초기화했습니다.", "Used one reset credit. The limits were reset."), {unknown:QB.errorText("reset_unknown")});
        };
        const flip = async on => {
            if (!on) return QB.run("reset_auto", {action:"disable", id:a.id}, t("자동 사용을 껐습니다. 이미 보낸 요청은 취소되지 않습니다.", "Automatic use is off. A request already sent is not cancelled."));
            const answer = await QB.ask({title:t("만료 직전 리셋권을 자동으로 쓸까요?", "Use expiring reset credits automatically?"), confirm:t("이 계정에서 켜기", "Turn on for this account"), phrase:consent(),
                body:[h("p.target", null, `${W.provider(a.provider)} `, QB.name(a.name)), h("ol", null,
                    h("li", null, t("만료 10분 전에 알립니다. 알림을 꺼도 자동 사용은 계속됩니다.", "You are alerted 10 minutes before expiry. Muting alerts does not stop automatic use.")),
                    h("li", null, t("만료 5분 전에 한도를 다시 확인합니다. 만료 뒤에 초기화될 한도 중 하나라도 5% 이상 썼으면 1개를 씁니다.", "Limits are rechecked 5 minutes before expiry. If any limit that resets after expiry is at least 5% used, one credit is used.")),
                    h("li", null, t("리셋권을 쓴 뒤 1시간 안에 또 쓰려 하면 막고, 모든 계정의 자동 사용을 끕니다.", "A second attempt within one hour is blocked and turns automatic use off for every account."))),
                    h("p", null, t("앞으로 받는 리셋권에도 적용됩니다. 쓴 리셋권은 되돌릴 수 없습니다.", "This also covers future credits. A used credit cannot be restored."))]});
            if (answer) QB.run("reset_auto", {action:"enable", id:a.id, binding:r.auto?.binding, auto_revision:QB.state.reset_auto?.revision, phrase:answer}, t("자동 사용을 켰습니다. 지금 쓰지는 않습니다.", "Automatic use is on. Nothing is used now."));
        };
        const log = (QB.state.reset_auto?.events || []).filter(e => !e.account || e.account === a.id);
        return QB.section([t("리셋권", "Reset credits")],
            QB.state.reset_auto?.blocked_until && h("p.warnbox", null, t(`안전을 위해 자동 사용이 멈췄습니다. ${fmt.whenLong(QB.state.reset_auto.blocked_until)}부터 다시 켤 수 있습니다.`, `Automatic use was stopped for safety. It can be turned on again after ${fmt.whenLong(QB.state.reset_auto.blocked_until)}.`)),
            QB.row([icon("ticket"), t("보유", "Held")], h("div.inline", null, h("b", {title:t(`${r.count}개`, String(r.count))}, r.count ? t(`${r.count}개`, String(r.count)) : t("없음","None")), new Set(r.grants.map(g => QB.pick(g.label || ""))).size === 1 && QB.pick(r.grants[0].label || "") && h("small.muted", null, QB.pick(r.grants[0].label)), r.grants.filter(g => g.expires_at).map(g => h("span.count", {title:t(`${fmt.whenLong(g.expires_at)} 만료`, `Expires ${fmt.whenLong(g.expires_at)}`)}, icon("clock"), t(`${fmt.span(new Date(g.expires_at) - QB.now())} 뒤 만료`, `expires in ${fmt.span(new Date(g.expires_at) - QB.now())}`))), r.count > 0 && button(t("1개 사용…","Use one…"), () => use(), {icon:"zap", key:"reset:use", disabled:!a.can.reset}), check),
                [t("한도를 바로 초기화하는 이용권입니다. 확인만으로는 쓰지 않습니다.", "A credit resets the limits right away. Checking never uses one."), r.grants.filter(g => g.expires_at).map(g => t(`${fmt.whenLong(g.expires_at)} 만료 (${fmt.span(new Date(g.expires_at) - QB.now())} 뒤)`, `expires ${fmt.whenLong(g.expires_at)} (in ${fmt.span(new Date(g.expires_at) - QB.now())})`)).join(" · "), r.refusal && t("지금은 쓸 수 없음","cannot be used now"), r.observed_at && t(`${fmt.ago(r.observed_at)} 확인`, `checked ${fmt.ago(r.observed_at)}`)].filter(Boolean).join(" · ")),
            QB.row([icon("zap"), t("만료 직전 자동 사용", "Use automatically before expiry")], QB.toggle(t("만료 직전 자동 사용", "Use automatically before expiry"), r.auto?.enabled, flip, {key:"reset:auto", disabled:!r.auto?.allowed && !r.auto?.enabled}),
                log.length ? log.map(e => `${fmt.when(e.at)} ${QB.autoEvent(e.kind)}`).join(" · ") : t("아직 자동으로 쓴 기록이 없습니다.", "Nothing has been used automatically yet.")));
    };
    const talks = a => {
        const mine = QB.state.conversations.filter(c => c.account === a.id);
        if (!mine.length) return null;
        return QB.section([t("이 계정의 대화", "Conversations on this account")],
            h("div.talks", null, mine.slice(0, 5).map(c => h("button.talk", {type:"button", "data-key":`talk:${c.id}`, onclick:() => QB.go({page:"conversations", conversation:c.id})},
                QB.talkDot(c), h("b", null, c.label), h("small", null, QB.talkState(c))))),
            mine.length > 5 && button(t(`모두 보기 (${mine.length})`, `Show all (${mine.length})`), () => QB.go({page:"conversations", account:a.id}), {key:"talks:all"}));
    };
    const signin = a => {
        const l = a.login;
        const source = {oauth:t("quota-baton에서 로그인","Signed in from quota-baton"), takeover:t("Claude Code·Codex에서 가져온 로그인","Taken over from Claude Code or Codex"), linked:t("다른 앱의 로그인을 함께 사용","Linked to another app’s sign-in")}[l.source];
        const op = (operation, done) => () => QB.run("account", {id:a.id, operation}, done);
        const off = async () => {
            if (a.user_state === "disabled") return op("enable", t("계정을 켰습니다.", "The account is on."))();
            if (await QB.ask({title:t("이 계정을 끌까요?", "Turn this account off?"), confirm:t("계정 끄기","Turn off"), body:[h("p.target", null, `${W.provider(a.provider)} `, QB.name(a.name)),
                h("p", null, t("로그인과 설정은 남겨 두고 이 계정만 쓰지 않습니다. 사용량 확인도 멈춥니다. 잠깐 쉬게 하려면 일시정지를 쓰세요.", "The sign-in and settings are kept, but the account is not used and its usage is no longer checked. To rest it briefly, use Pause."))]})) op("disable", t("계정을 껐습니다.", "The account is off."))();
        };
        const remove = async () => {
            if (await QB.ask({title:t("이 계정을 quota-baton에서 삭제할까요?", "Remove this account from quota-baton?"), confirm:t("계정 삭제","Remove account"), danger:true,
                body:[h("p.target", null, `${W.provider(a.provider)} `, QB.name(a.name), a.name.email && h("small", null, a.name.email)), h("p", null, t("저장된 로그인과 이 계정의 설정을 지웁니다. Claude·OpenAI 쪽 로그인과 구독은 취소되지 않습니다. 다시 쓰려면 새로 로그인해야 합니다.", "The stored sign-in and this account’s settings are removed. This does not revoke the sign-in or cancel the subscription at the provider. You would need to sign in again."))]}))
                if (await QB.run("account_delete", {id:a.id, confirm:true}, t("계정을 삭제했습니다.", "The account was removed."))) QB.go({page:"accounts"}, true);
        };
        return QB.section([t("로그인과 관리", "Sign-in and account")],
            QB.row([icon("login"), t("로그인", "Sign-in")], h("div.inline", null, h("span", null, l.ok ? t("정상","Working") : t("다시 로그인 필요","Sign in again")), a.can.relogin && button(t("다시 로그인…","Sign in again…"), relogin(a), {key:"relogin"})),
                [source, l.last_refresh_at && t(`${fmt.ago(l.last_refresh_at)} 갱신`, `renewed ${fmt.ago(l.last_refresh_at)}`)].filter(Boolean).join(" · ")),
            QB.row([icon("refresh"), t("지금 갱신", "Renew now")], h("div.inline", null,
                button(t("사용량 새로고침","Refresh usage"), op("refresh_usage", t("사용량을 새로 확인했습니다.", "Usage was checked.")), {icon:"refresh", key:"ref:usage", disabled:!a.can.refresh_usage}),
                button(t("로그인 갱신","Renew sign-in"), op("refresh_token", t("로그인을 갱신했습니다.", "The sign-in was renewed.")), {icon:"key", key:"ref:token", disabled:!a.can.refresh_token}),
                a.can.release_hold && button(t("한도 해제로 보고 다시 시도","Treat the limit as cleared and retry"), op("release_hold", t("다음 요청에서 다시 확인합니다.", "The next request checks again.")), {key:"ref:hold"})), t("‘로그인 갱신’은 저장된 로그인의 유효 시간만 늘립니다. 그래도 안 되면 다시 로그인하세요.", "Renewing extends the stored sign-in. If that does not help, sign in again.")),
            QB.row([icon("power"), t("사용 중단", "Stop using")], h("div.inline", null, button(a.user_state === "disabled" ? t("계정 켜기","Turn on") : t("계정 끄기…","Turn off…"), off, {icon:"power", key:"off"}),
                button(t("계정 삭제…","Remove account…"), remove, {icon:"trash", key:"delete", kind:"danger", disabled:!a.can.delete})), t("끄면 일시정지와 달리 사용량 확인도 멈춥니다. 삭제하면 로그인도 지웁니다.", "Unlike Pause, turning it off also stops usage checks. Removing it deletes the sign-in too.")));
    };
    // What /privacy-settings shows for one account. Claude Code cannot open it through a relay, so it is here.
    const training = a => {
        if (a.provider !== "claude") return null;
        const title = t("개인정보 보호", "Privacy");
        const label = [icon("shield"), t("대화로 모델 학습", "Train on chats")];
        const about = t("허용하면 Anthropic이 이 계정으로 보낸 대화를 모델 학습에 쓰고 최대 5년 보관합니다. 허용하지 않으면 30일 보관합니다. 대화는 여러 계정을 오갈 수 있으니 계정마다 확인하세요. Claude Code의 /privacy-settings에 있는 설정과 같습니다.",
            "If allowed, Anthropic may train on the chats this account sends and keeps them for up to 5 years. If not, for 30 days. A conversation can move between accounts, so check each one. This is the setting behind /privacy-settings in Claude Code.");
        if (!a.login.ok) return QB.section(title, QB.row(label, h("span.muted", null, t("다시 로그인하면 볼 수 있음", "Sign in again to see it")), about));
        const at = h("div.inline", {"aria-live":"polite"}, h("span.muted", null, t("확인 중…", "Checking…")));
        const set = async allowed => {
            if (allowed && !await QB.ask({title:t("모델 학습에 쓰도록 허용할까요?", "Allow training on your chats?"), confirm:t("허용", "Allow"), body:[h("p", null, QB.name(a.name)),
                h("p", null, t("지금부터 이 계정으로 보내는 모든 대화와 코딩 내용이 대상이며, Anthropic이 최대 5년 보관합니다.", "This covers every chat and coding session sent through this account from now on. Anthropic keeps them for up to 5 years."))]})) return;
            const r = await QB.run("training_set", {id:a.id, allowed, confirm:allowed}, allowed ? t("이 계정의 대화를 학습에 쓰도록 허용했습니다.", "Training is allowed for this account.") : t("이 계정의 대화를 학습에 쓰지 않게 했습니다.", "Training is off for this account."),
                {unknown:t("바뀌었는지 확인하지 못했습니다. 현재 값을 다시 확인합니다.", "It is unknown whether this changed. The current value is being read.")});
            QB.loaded("training", a.id, r?.training);
        };
        // A failure is kept like an answer: the page redraws often, and each reading goes to the provider.
        QB.load({slot:"training", id:a.id, fresh:300000, node:at, read:() => QB.api.training(a.id).catch(e => ({failed:e.code || "core_unavailable"})), failed:() => {},
            draw:r => at.replaceChildren(...(!r ? [h("span.muted", null, t("코어를 업데이트하면 볼 수 있음", "Update the core to see it"))]
                : r.failed ? [h("span.muted", null, QB.errorText(r.failed)), button(t("다시 확인","Check again"), () => QB.loaded("training", a.id), {icon:"refresh", key:"training:again"})]
                : !r.applies ? [h("span", null, t("이 요금제는 학습에 쓰이지 않음", "Not used for training on this plan"))]
                : [QB.choices(label[1], [[false, t("허용 안 함", "Not allowed")], [true, t("허용", "Allowed")]], r.allowed, set, {key:"training"}), r.allowed === null && h("span.muted", null, t("아직 고르지 않음", "Not chosen yet"))].filter(Boolean)))});
        return QB.section(title, QB.row(label, at, about));
    };
    // The same story in a glance: one line for now, one icon line for what comes next. The full sentences are behind the info button.
    const brief = (a, view) => {
        if (view && policyState(a)) {
            const head = [view.other, view.headline].filter(Boolean).join(" · ");
            return [head, []];
        }
        const limited = a.windows.find(w => w.limited === a.state) || a.windows.find(w => w.limited);
        const until = limited?.reset_at ? fmt.whenLong(limited.reset_at) : "";
        const waiting = QB.state.conversations.filter(c => c.account === a.id && c.waiting).length;
        const stop = a.windows.map(w => stopAt(a,w)).filter(Boolean).sort((x, y) => new Date(x.at) - new Date(y.at))[0];
        const kept = a.windows.some(w => floor(a,w) > 0 && floor(a,w) < 100);
        const next = stop?.kept && flexible(a,stop.window)
            ? ["clock", t(`${fmt.whenLong(stop.at)}쯤 유연 한도에 도달할 것으로 예상`, `Expected to reach the flexible threshold around ${fmt.whenLong(stop.at)}`)]
            : !stop && a.windows.some(w => flexible(a,w))
            ? ["clock", t("유연 한도에 닿으면 사용 속도를 다시 확인", "Pace is checked at the flexible threshold")]
            : stop && (stop.kept || !a.credits?.allowed) ? ["move", t(`${fmt.whenLong(stop.at)}쯤부터 새 대화는 다른 계정으로`, `From around ${fmt.whenLong(stop.at)}, new conversations go to another account`)]
            : kept ? ["move", t("남겨 둘 양에 닿으면 새 대화는 다른 계정으로", "At the kept amount, new conversations go to another account")]
            : a.credits?.allowed ? ["coins", t("다 쓰면 유료 크레딧으로 계속", "When used up, continues on paid credits")] : ["move", t("다 쓰면 새 대화는 다른 계정으로", "When used up, new conversations go to another account")];
        const away = [a.next_account ? ["move", t(`새 대화는 ${QB.accountName(a.next_account)} 계정으로`, `New conversations go to ${QB.accountName(a.next_account)}`)] : ["hourglass", t("받을 계정이 없으면 그때까지 대기", "Requests wait if no account can take them")],
            waiting > 0 && ["hourglass", t(`대화 ${waiting}개는 여기서 대기`, `${QB.count(waiting, "conversation")} waiting here`)]].filter(Boolean);
        switch (a.state) {
        case "in_use": return [t(`대화 ${a.active_conversations}개 사용 중`, `${QB.count(a.active_conversations, "conversation")} running`), [next, next[0] === "move" && ["hourglass", t("하던 대화도 그때 대화마다 정한 대로 대기하거나 이동", "Current ones then wait or switch, as set for each")]].filter(Boolean)];
        case "ready": return [t("새 대화를 받을 수 있음", "Ready for new conversations"), [next]];
        case "quota": return [until ? t(`${until}까지 쉼`, `Resting until ${until}`) : t("한도 소진", "Limit reached"), away];
        case "credits": return [t("유료 크레딧으로 계속하는 중", "Running on paid credits"), until ? [["refresh", t(`${until}부터 다시 구독 사용량으로`, `Back to the subscription ${until}`)]] : []];
        case "paused":
        case "paused-free": return [t("대화 일시정지", "Chats paused"), [a.login.ok
            ? ["activity", t("사용량 확인은 계속", "Usage checks continue")] : ["login", loginNeeded()]]];
        case "drain": return [a.active_conversations ? t(`하던 대화 ${a.active_conversations}개만 계속`, `Only ${QB.count(a.active_conversations, "current conversation")} may continue`) : t("새 대화를 받지 않음", "No new conversations"), []];
        case "disabled": return [t("요청을 보내지 않음", "No requests are sent"), []];
        default: return [t("요청을 보내지 못함", "Requests cannot be sent"), advice(a) ? [["alert", advice(a)]] : []];
        }
    };
    const day = iso => new Date(iso).toLocaleDateString(QB.locale(), {year:"2-digit", month:"numeric", day:"numeric"});
    const detail = (a, history) => {
        const view = QB.reserveView(a);
        const [head, steps] = brief(a, view);
        if (view?.count) steps.unshift(["activity", view.count]);
        const notes = a.notes || [];
        const [whyFlip, why] = QB.info(t("지금 상태","Current state"), [QB.story(a), !policyState(a) && view?.help, a.forecast_lines, notes].flat().filter(Boolean).join(" "));
        const paused = a.user_state === "paused";
        const todo = a.user_state === "active" && fix(a);
        const primary = todo ? button(todo.text, todo.go, {key:"main", icon:todo.icon, kind:"primary"})
            : a.user_state === "disabled" ? button(t("계정 켜기","Turn on"), () => QB.run("account", {id:a.id, operation:"enable"}, t("계정을 켰습니다.", "The account is on.")), {key:"main", icon:"power", kind:"primary"})
            : button(paused ? t("다시 시작","Resume") : t("일시정지","Pause"), async () => {
                if (paused) return resume(a);
                const reply = await QB.run("account", {id:a.id, operation:"pause"});
                if (reply) QB.notice(reply.state?.accounts.find(x => x.id === a.id)?.login.ok === false
                    ? t("대화를 일시정지했습니다. 다시 로그인하면 사용량을 확인합니다.", "Chats paused. Sign in again to resume usage checks.")
                    : t("대화를 일시정지했습니다. 이미 보낸 요청은 끝까지 처리하고 사용량은 계속 확인합니다.", "Chats paused. Requests already sent will finish. Usage checks continue."));
            }, {key:"main", icon:paused ? "play" : "pause", kind:paused ? "primary" : ""});
        const copied = async (value, what) => QB.notice(await QB.copy(value) ? t(`${what} 복사했습니다.`, `Copied the ${what}.`) : t("복사하지 못했습니다.", "Could not copy."), "ok");
        return [h("header.dhead", null,
                h("div.dtitle", null, QB.providerMark(a.provider), h("h1", {tabindex:"-1", id:"detail-title"}, QB.name(a.name)), chip(a, view)),
                h("p.ids", null, a.plan && h("span", null, a.plan), QB.state.settings.private_names ? h("span", null, icon("eyeoff"), t("이름 가림","Name hidden")) : h("span", null, icon("mail"), a.name.email || t("이메일 없음","No email")), !QB.state.settings.private_names && a.name.email && button(t("이메일 복사","Copy email"), () => copied(a.name.email, t("이메일을","email")), {icon:"copy", only:true, key:"copy"}),
                    a.name.tag !== a.id && h("span.mono", null, a.id), a.subscription && h("span", null, icon("calendar"), a.subscription.kind === "since" ? t(`${day(a.subscription.at)}부터 구독`, `since ${day(a.subscription.at)}`) : t(`${day(a.subscription.at)}까지 구독`, `until ${day(a.subscription.at)}`)), a.outside_used && h("span", {title:t("quota-baton 밖에서도 쓰고 있어 더 빨리 줄 수 있습니다", "Also used outside quota-baton, so it may drop faster")}, icon("external"), t("밖에서도 사용","Used elsewhere too"))),
                h("div.story", null, h("div", null, h("p.brief", null, h("b", null, head), whyFlip), steps.map(([glyph, text]) => h("p.step", null, icon(glyph), text)), why, idle(a) && !a.login.ok && h("p", null, t("다시 켜려면 로그인도 다시 해야 합니다.", "It also needs a new sign-in before it can be used.")),
                    a.pacing_until && new Date(a.pacing_until) > QB.now() && h("p", null, t("요청이 몰려 잠시 간격을 두고 보내고 있습니다.", "Requests are being spaced out for a moment.")),
                    a.state === "quota" && a.credits?.balance > 0 && !a.credits.allowed && QB.state.providers.find(p => p.provider === a.provider)?.usable === 0 && button(t("유료 크레딧으로 이어 가기…","Continue on paid credits…"), () => creditFlip(a)(true), {key:"credits:go"})), primary),
                a.model_limits.map(m => h("p.note", null, t(`${m.model}만 ${fmt.whenLong(m.until)}까지 사용 불가`, `${m.model} unavailable until ${fmt.whenLong(m.until)}`)))),
            usage(a, history), newWork(a), credits(a), resets(a), talks(a), training(a), signin(a)];
    };

    /* ---------- right: summary of everything ---------- */
    const task = a => h("li", null, icon("alert"), h("div", null, h("span.who", null, QB.providerMark(a.provider), QB.name(a.name)), h("small", null, W.state(a.state, a.state_text)[0])), button(fix(a).text, fix(a).go, {key:`task:${a.id}`, kind:"primary"}));
    const summary = (state, history) => {
        const tasks = state.accounts.filter(QB.needsYou).map(task);
        const recent = h("div.recent", {"aria-live":"off"});
        const line = p => {
            const first = state.accounts.filter(a => a.provider === p.provider && a.user_state === "active")
                .flatMap(a => a.windows.map(w => stopAt(a,w)).filter(Boolean).map(x => ({...x, account:a.id})))
                .sort((x, y) => new Date(x.at) - new Date(y.at))[0];
            return h("article.prov-sum", null, QB.providerOverview(p, history, {first}));
        };
        QB.load({slot:"recent", node:recent, read:() => QB.api.activity({days:2}),
            draw:r => recent.replaceChildren(...(r.rows.length ? r.rows.slice(0, 5).map(QB.eventRow)
                : [h("p.muted", null, t("최근 이틀간 기록 없음","No activity in the past two days"))])),
            failed:again => recent.replaceChildren(QB.loadFailed(again))});
        const m = state.move_cost;
        const fold = (key, glyph, label, ...children) => h("details.summary-fold", {"data-key":key},
            h("summary", {"data-key":"fold:"+key}, icon(glyph), label, icon("down","caret")), children);
        return [h("header.dhead", null, h("h1", {tabindex:"-1", id:"detail-title"}, t("전체 요약","Summary"))),
            h("div.provs", null, state.providers.filter(p => p.total || QB.sharedReset(state, p.provider) > QB.now()).map(line)),
            tasks.length > 0 && h("section.sec.todo", null, h("h3", null, t("할 일", "Needs you")), h("ul", null, tasks)),
            h("div.summary-recent", null, fold("recent", "history", t("최근 기록","Recent activity"), recent),
                h("button.link", {type:"button", "data-key":"recent:all", onclick:() => QB.go({page:"activity"})},
                    t("모두 보기","Show all"), icon("right"))),
            m && fold("movecost", "move", t("계정을 옮기며 다시 읽은 토큰", "Tokens reread after account changes"),
                QB.row(t("최근 1시간", "Last hour"), h("b", null, fmt.num(m.hour_tokens))), QB.row(t("최근 24시간", "Last 24 hours"), h("b", null, fmt.num(m.day_tokens)),
                    t(`${fmt.whenLong(m.observed_since)}부터 측정 · 측정 ${m.known}건, 미측정 ${m.unknown}건`, `measured since ${fmt.whenLong(m.observed_since)} · ${m.known} measured, ${m.unknown} not`)))];
    };
    const welcome = () => h("div.empty", null, h("h1", null, t("계정을 추가하면 시작됩니다", "Add an account to start")), h("p", null, t("Claude나 Codex 구독 계정으로 로그인하면 남은 사용량을 보고 여러 계정에 나눠 쓸 수 있습니다.", "Sign in with a Claude or Codex subscription to see what is left and share work across accounts.")),
        button(t("계정 추가","Add account"), () => QB.go({page:"accounts", add:"subscription"}), {icon:"plus", kind:"primary", key:"add2"}));

    pages.accounts = (state, route) => {
        const picked = !!(route.account || route.key || route.add || route.summary);
        const split = h("div.split", {class:picked ? "picked" : ""});
        let history;
        if (state.accounts.length) QB.load({slot:"history", fresh:30000, node:split, read:() => QB.api.history(),
            draw:data => { history = data; }, failed:() => {}});
        const a = route.account && account(route.account);
        const k = route.key && state.keys.find(x => x.id === route.key);
        const missing = (route.account && !a) || (route.key && !k);
        const right = route.add ? QB.connectPanel(route, a) : a ? detail(a, history) : k ? QB.keyPanel(k) : missing
            ? h("div.empty", null, h("h1", null, t("계정을 찾지 못했습니다", "That account was not found")), h("p", null, t("삭제되었거나 다른 PC의 계정일 수 있습니다. 목록에서 고르세요.", "It may have been removed. Choose one from the list.")))
            : state.accounts.length ? summary(state, history) : !state.data_at ? h("div.empty", null, h("h1", null, t("코어에 연결할 수 없습니다", "The core cannot be reached")), h("p", null, t("다시 연결되면 계정이 여기에 나타납니다.", "Your accounts appear here when it reconnects."))) : welcome();
        split.append(list(state, route, history),
            h("div.detail", {"data-scroll":"detail"}, picked && QB.backButton(t("계정 목록","Accounts"), {page:"accounts"}), right));
        return split;
    };
})();
