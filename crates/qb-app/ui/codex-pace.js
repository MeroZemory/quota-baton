"use strict";
// 전역 조절은 한 번에 저장한다. 예상·현재 설정·마지막 요청 판정은 서로 대신하지 않는다.
(() => {
    const {t, h, icon, button, fmt} = QB;
    const grace = 3 * 3600;
    const goalTime = p => p.until - (p.after_goal ? grace : 0);
    const key = "set:codex_pace";
    const reserveOption = p => typeof p?.use_reserve === "boolean";
    const off = p => ({mode:"off", until:0, slow_fast:false, ...(reserveOption(p) ? {use_reserve:false} : {}), accounts:[]});
    const active = (p, now = QB.now()) => p && p.mode !== "off" && p.until * 1000 > now ? p : null;
    const suspended = state => !!active(state.settings.codex_pace) && state.runtime?.codex_pace?.mode === "off";
    const target = (a, state = QB.state, now = QB.now()) => {
        const p = active(state.runtime?.codex_pace, now);
        return p?.accounts.includes(a.id) ? p : null;
    };
    // 코어가 정한 계정·공통 마감 중 이른 값이다. 0은 리셋권 마감 미확인, null은 별도 마감 없음.
    const deadline = (a,p) => p.mode === "balance" && a.pace_deadline != null
        ? Math.min(a.pace_deadline, p.until) : p.until;
    const policy = (a, state = QB.state, now = QB.now()) => {
        const p = target(a, state, now);
        return p && !["stopped","target_unknown"].includes(a.pace_status) && deadline(a,p)*1000 > now ? p : null;
    };
    // 계획의 선택만으로 계정에 적용됐다고 추정하지 않는다.
    const reserveUntil = (a, state, now = QB.now()) => {
        const p = a.pace_uses_reserve === true && policy(a, state, now);
        const end = a.pace_reserve_until;
        // 코어에서 해당 계정에 허용한 시각보다 긴 속도 설정이 남아 있을 수 있다.
        return p?.use_reserve === true && Number.isSafeInteger(end) && end * 1000 > now
            ? Math.min(end, deadline(a,p)) : 0;
    };
    // 종료 시각에 다시 그릴 때 다음 상태가 아직 오지 않았으면 저장한 기준으로 돌아간다.
    const reserveFloor = (a, w, state, now) => {
        const saved = a["reserve_" + w.reserve_field];
        return w.reserve_pct === 0 && saved > 0 && (saved === 100 || !reserveUntil(a, state, now))
            ? saved : w.reserve_pct;
    };
    const stopped = state => {
        const p = active(state.runtime?.codex_pace);
        return p ? state.accounts.filter(a => ["stopped","target_unknown"].includes(a.pace_status) && p.accounts.includes(a.id)).length : 0;
    };
    const stoppedNotice = state => {
        const count = stopped(state);
        if (!count) return "";
        const total = state.runtime.codex_pace.accounts.length;
        const message = total === 1 ? t("선택한 계정 1개에서 조절이 중지됐습니다.", "Speed control stopped for the selected account.")
            : count === total ? t(`선택한 계정 ${total}개 모두 조절이 중지됐습니다.`, `Speed control stopped for all ${total} accounts.`)
            : t(`선택한 계정 ${total}개 중 ${count}개에서 조절이 중지됐습니다.`, `Speed control stopped for ${count} of ${total} accounts.`);
        return message + t(" 해당 계정의 한도 회차와 마감을 확인한 뒤 다시 적용하세요.",
            " Check quota windows and deadlines, then reapply.");
    };
    const same = (a, b) => !!a && !!b && a.mode === b.mode && a.until === b.until && !!a.after_goal === !!b.after_goal &&
        !!a.account_first === !!b.account_first && a.use_reserve === b.use_reserve &&
        a.slow_fast === b.slow_fast && a.accounts.length === b.accounts.length &&
        a.accounts.every(id => b.accounts.includes(id));
    const modeName = m => ({off:t("꺼짐","Off"), balance:t("밸런스","Balance"), boost:t("부스트","Boost")})[m];
    const when = seconds => fmt.whenLong(new Date(seconds * 1000));
    const untilText = seconds => t(`${when(seconds)}까지`, `until ${when(seconds)}`);
    const deadlineIssue = (a,p) => {
        if (p.mode !== "balance" || a.pace_deadline == null) return "";
        if (a.pace_deadline === 0) return t("리셋권 마감 미확인 · 밸런스 적용 불가", "Reset credit deadline unknown · Balance unavailable");
        return a.pace_deadline * 1000 <= QB.now() ? t("마감 지남 · 다시 확인 필요", "Deadline passed · check again") : "";
    };
    const reserveLabel = use => use ? t("예약분 포함","Reserves included") : t("계정 정책 유지","Account rules");
    const accountReserve = (a,p) => {
        if (!reserveOption(p)) return "";
        if (a.reserve_5h === 100 || a.reserve_7d === 100) return t("100% 차단 유지","100% block in effect");
        if (!a.reserve_5h && !a.reserve_7d) return "";
        const end = reserveUntil(a);
        return end && end < deadline(a,p) ? t(`예약분은 ${when(end)}까지 포함`, `Reserves included until ${when(end)}`)
            : reserveLabel(!!end);
    };
    const reserveHelp = use => use
        ? t("선택한 계정은 조절이 끝나거나 한도 회차가 바뀔 때까지 5시간·주간 예약분(유연·고정 1–99%)도 쓸 수 있습니다. 100% 차단과 유료 크레딧·결제 보호는 유지됩니다.",
            "Selected accounts may use 5-hour and weekly reserves (1–99%, flexible or fixed) until control ends or the quota window changes. 100% blocks and protections for paid credits and charges stay in place.")
        : t("선택한 계정의 5시간·주간 설정을 따릅니다. 고정은 정한 비율을 남기고, 유연은 사용 속도에 따라 예약분을 일부 쓸 수 있습니다.",
            "Keep each account’s 5-hour and weekly rules. Fixed keeps the full reserve. Flexible may use part of it depending on the usage rate.");
    const goal = (a,p,preview = true) => {
        const issue = deadlineIssue(a,p);
        const earlier = deadline(a,p) < p.until;
        const targetTime = issue || (earlier ? t(`마감 ${when(a.pace_deadline)}`, `Deadline ${when(a.pace_deadline)}`) : "");
        const fields = ["5h","7d"].filter(k => Number.isFinite(a["reserve_" + k]) && a["reserve_" + k] > 0);
        const blocked = fields.filter(k => a["reserve_" + k] === 100).map(QB.words.window).join(" · ");
        const amounts = fields.map(k => {
            const soft = a.quota_policy?.["soft_" + k];
            const mode = reserveOption(p) && typeof soft === "boolean" ? (soft ? t("유연","Flexible") : t("고정","Fixed")) : "";
            return [QB.words.window(k), mode, a["reserve_" + k] + "%"].filter(Boolean).join(" ");
        }).join(" · ");
        const include = p.use_reserve && !issue && p.accounts.includes(a.id) && (preview || reserveUntil(a));
        const reserve = blocked && reserveOption(p) ? t(`${blocked} 100% 차단 유지`, `${blocked} 100% block stays in place`)
            : amounts && include ? [preview ? reserveLabel(true) : accountReserve(a,p), amounts].join(" · ")
            : amounts ? t(`남길 양 ${amounts}`, `Keep ${amounts}`)
            : a.reserve_5h === 0 && a.reserve_7d === 0 ? t("남길 양 없음","No reserve") : "";
        return [targetTime,reserve].filter(Boolean).join(" · ");
    };
    const priority = (a, p = policy(a), speed = active(a.speed)) => {
        if (!speed || !p?.accounts.includes(a.id) || p.mode === "off") return "";
        const tier = speed.mode === "fast" ? "Fast" : t("표준","Standard");
        return p.account_first ? t(`계정 ${tier} 고정`, `Account · ${tier}`)
            : t(`전역 ${modeName(p.mode)} 우선`, `Global ${modeName(p.mode)}`);
    };
    const held = a => a.pace_status === "target_unknown" && target(a) && !target(a).account_first;
    const overrideNote = (a, speed) => {
        if (held(a)) return t("마감을 확인할 수 없어 고정 적용을 보류합니다. 전역 설정을 확인하세요.",
            "Override on hold until the deadline is known. Check global speed control.");
        const p = policy(a);
        if (!p || p.account_first) return afterOverride(a, speed.until);
        const end = deadline(a,p);
        const tier = speed.mode === "fast" ? "Fast" : t("표준","Standard");
        return end < speed.until
            ? t(`${when(end)}까지 전역 설정이 우선합니다. 이후 ${when(speed.until)}까지 ${tier} 고정으로 돌아갑니다.`,
                `Global control takes priority until ${when(end)}. Then ${tier} applies until ${when(speed.until)}.`)
            : t("전역 설정이 우선합니다. 고정이 먼저 만료되면 다시 적용되지 않습니다.",
                "Global control takes priority. An expired override will not resume.");
    };
    const afterOverride = (a, end) => {
        const p = target(a);
        const cli = t("고정이 끝나면 CLI 설정을 따릅니다.", "When the override ends, the CLI settings apply.");
        if (!p || a.pace_status === "stopped" || end >= p.until) return cli;
        if (deadlineIssue(a,p)) return t("마감이 불확실해 고정 종료 후 밸런스로 돌아가지 않을 수 있습니다.",
            "The deadline is uncertain. Balance may remain off after the override.");
        if (deadline(a,p) <= end) return t(`밸런스 마감이 ${when(deadline(a,p))}입니다. ${cli}`,
            `The Balance deadline is ${when(deadline(a,p))}. ${cli}`);
        return t(`고정 종료 시 ${modeName(p.mode)}가 유효하면 그 설정을 따릅니다. 중지된 경우에는 CLI 설정을 따릅니다.`,
            `When the override ends, ${modeName(p.mode)} applies if still active. Otherwise the CLI settings apply.`);
    };
    const summary = p => p ? [modeName(p.mode), t(`계정 ${p.accounts.length}개`, QB.count(p.accounts.length, "account")),
        reserveOption(p) && reserveLabel(p.use_reserve), untilText(p.until)].filter(Boolean).join(" · ") : modeName("off");
    const localDate = seconds => {
        const date = new Date(seconds * 1000);
        return seconds > 0 && Number.isFinite(date.getTime())
            ? new Date(date.getTime() - date.getTimezoneOffset() * 60000).toISOString().slice(0,16) : "";
    };
    // 만료된 기간의 대상과 감속 허용을 다음 기간으로 물려주지 않는다.
    const form = (p, runtime = p, graceSecs = 0) => {
        const {use_reserve, ...value} = active(p) || off();
        // 구 코어에는 새 필드를 보내지 않는다. 새 기간만 예약분 사용을 기본으로 제안한다.
        const reserve = reserveOption(p) && reserveOption(runtime) ? {use_reserve:value.mode === "off" || use_reserve} : {};
        const until = goalTime(value);
        const extra = graceSecs === grace && value.mode === "off" ? {after_goal:true} : {};
        return {...value, ...reserve, ...extra, until, date:localDate(until), slow_fast:value.mode === "balance" ? value.slow_fast : true};
    };
    const request = d => {
        if (d.mode === "off") return off(d);
        // 시각을 수정하지 않았다면 앱 밖에서 설정한 초 단위까지 유지한다.
        const until = d.date === localDate(d.until) ? d.until : Date.parse(d.date) / 1000;
        return {mode:d.mode, until:until + (d.after_goal ? grace : 0), ...(d.after_goal ? {after_goal:true} : {}),
            ...(d.account_first ? {account_first:true} : {}),
            ...(reserveOption(d) ? {use_reserve:d.use_reserve} : {}), slow_fast:d.mode === "balance" && d.slow_fast, accounts:d.accounts};
    };
    const reason = code => ({
        manual:t("계정 고정 우선","Account override"),
        target_unknown:t("마감 미확인 · 확인 후 다시 적용","Deadline unknown · check and reapply"),
        pool_unknown:t("계정 간 속도 비교 불가 · 조절 보류","Rates not comparable · control on hold"),
        fixed_excess:t("고정 계정만으로 목표 속도 도달","Fixed accounts already meet the target rate"),
        excluded:t("조절 대상 아님","Excluded"),
        waiting:t("사용량 확인 대기","Waiting for usage"),
        stale:t("최신 사용량 필요","Usage out of date"),
        protected:t("보호 기준 적용","Protection in effect"),
        unknown:t("판정 자료 부족","Insufficient data"),
        limited:t("표준 유지","Kept Standard"),
        stopped:t("회차·목표 변경으로 중지 · 다시 적용 필요","Stopped after a quota window or target changed · reapply to resume"),
        balanced:t("목표 범위","On target"),
        fast:t("Fast 요청 선택","Fast requested"),
        standard:t("표준 요청 선택","Standard requested"),
        keep_fast:t("CLI Fast 유지","Kept CLI Fast"),
        no_slow:t("감속 안 함 · 마감 전 소진 가능","No slowdown · may run out early"),
        unsupported:t("지원 대상 아님","Unsupported request"),
        unconfirmed:t("처리 등급 미확인","Service tier unconfirmed")
    })[code] || t("판정 확인 필요","Decision unknown");
    const last = a => {
        if (!a.pace_status) return t("아직 판정 없음","No decision yet");
        const value = reason(a.pace_status);
        // 저장 직후나 고정 중에는 실제 요청 판정이 없어도 상태가 표시된다.
        return ["manual","waiting","stopped","target_unknown"].includes(a.pace_status) ? value
            : t(`마지막 판정 · ${value}`, `Last decision · ${value}`);
    };

    // 코어 소식이 없어도 시한에 맞춰 화면에서 조절·수동 고정을 걷어 낸다.
    let due = Infinity, timer;
    const watch = seconds => {
        const at = seconds * 1000;
        if (!(at > QB.now() && at < due)) return;
        clearTimeout(timer);
        due = at;
        timer = setTimeout(() => {
            due = Infinity;
            QB.refresh();
        }, Math.min(2147483647, at - QB.now()));
    };
    const open = async () => {
        await QB.go({page:"settings", section:"pace"});
        document.querySelector('#s-pace [aria-pressed="true"]')?.focus({preventScroll:true});
    };
    const link = a => {
        if (!QB.state.settings.codex_pace) return null;
        const value = QB.state.runtime?.codex_pace;
        const p = active(value);
        watch(p?.until);
        watch(QB.state.settings.codex_pace.until);
        const name = t("속도 조절","Speed control");
        const count = stopped(QB.state);
        const included = a && target(a);
        if (included) {
            watch(deadline(a,p));
            watch(reserveUntil(a));
        }
        const text = !value ? t("적용 확인 필요","Check current settings")
            : included && a.pace_status === "target_unknown" ? reason(a.pace_status)
            : suspended(QB.state) || (included && a.pace_status === "stopped") ? t("중지됨 · 다시 적용 필요","Stopped · reapply to resume")
            : a && p ? (included ? deadlineIssue(a,p) || [modeName(p.mode),
                untilText(deadline(a,p)), accountReserve(a,p)].filter(Boolean).join(" · ")
                : t("이 계정 제외","Account excluded")) : summary(p) + (count ? t(` · ${count}개 중지`, ` · ${count} stopped`) : "");
        return h("button.link.reset-edit.pace-link", {type:"button", "data-key":"pace:open", onclick:open},
            icon("activity"), h("span", null, name, " · ", text), icon("right"));
    };

    const constraint = (a,checked) => {
        const notes = [];
        if (a.drain && a.user_state === "active") {
            notes.push(t("새 대화 중지 · 자동 가속 안 함","No new chats · no automatic boost"));
        } else if (a.user_state !== "active" || !["ready","in_use"].includes(a.state)) {
            notes.push(QB.words.state(a.user_state !== "active" ? a.user_state : a.state, a.state_text)[0]);
        }
        if (active(a.speed)) {
            watch(a.speed.until);
            const speed = a.speed.mode === "fast" ? "Fast" : t("표준","Standard");
            if (!checked) notes.push(t(`${speed} 고정 · ${untilText(a.speed.until)}`, `${speed} override ${untilText(a.speed.until)}`));
        }
        const c = a.credits;
        if (c?.allowed || c?.in_use || c?.unlimited || c?.has_credits || c?.balance > 0) {
            notes.push(t("유료 크레딧 · 자동 가속 안 함","Paid credits · no automatic boost"));
        } else if (c?.balance !== 0 || c.unlimited !== false || c.has_credits !== false) {
            notes.push(t("크레딧 미확인 · 자동 가속 보류","Credits unknown · boost on hold"));
        }
        return notes.join(" · ");
    };
    const issues = (d, accounts, saved) => {
        if (d.mode === "off") return "";
        const p = request(d);
        const resume = saved?.after_goal && p.after_goal && saved.until === p.until && active(saved);
        if (!Number.isSafeInteger(p.until) || (!resume && goalTime(p) * 1000 <= QB.now()) || localDate(goalTime(p)) !== d.date)
            return t("현재보다 늦은 목표 시각을 지정하세요.","Choose a target time in the future.");
        if (!p.accounts.length) return t("계정을 하나 이상 선택하세요.","Select at least one account.");
        if (p.accounts.some(id => !accounts.some(a => a.id === id)))
            return t("목록에서 사라진 계정을 선택에서 제외하세요.","Remove missing accounts from the selection.");
        return "";
    };
    const accountList = (accounts, chosen, set, reapply) => {
        const goals = new Map();
        const included = new Set(chosen);
        const available = accounts.filter(a => a.user_state === "active").map(a => a.id);
        const all = available.length > 0 && available.every(id => included.has(id));
        const present = accounts.filter(a => included.has(a.id)).map(a => a.id);
        const missing = chosen.length - present.length;
        const count = t(`${present.length}개 선택`, `${present.length} selected`);
        const select = ids => set({accounts:ids});
        const change = (id, checked) => select(checked ? [...chosen, id] : chosen.filter(x => x !== id));
        const node = h("div.pace-scope", null,
            h("div.inline", null, h("b", null, count),
                available.length > 0 && button(all ? t("선택 해제","Deselect all") : t("활성 계정 모두 선택","Select all active"),
                    () => select(all ? [] : [...new Set([...chosen,...available])]), {key:"pace:all", kind:"small"}),
                missing > 0 && button(t(`사라진 계정 ${missing}개 제외`, `Remove ${QB.count(missing,"missing account")}`),
                    () => select(present), {key:"pace:remove", kind:"small"})),
            accounts.length > 0 && h("div.pace-accounts", {"data-scroll":"pace-accounts", role:"group", "aria-label":t("대상 계정","Included accounts")},
                accounts.map(a => {
                    const checked = included.has(a.id), note = constraint(a,checked);
                    const disabled = a.user_state !== "active" && !checked;
                    if (checked) {
                        watch(a.pace_deadline);
                        watch(reserveUntil(a));
                        goals.set(a, h("small.pace-goal"));
                    }
                    // 앱이 받은 가림 이름만 사용한다. 계정 선택에는 이메일 툴팁이 필요 없다.
                    const name = QB.state.settings.private_names ? {main:a.name.main, tag:a.name.tag} : a.name;
                    return h("label.pace-account", null,
                        h("input", {type:"checkbox", checked, disabled, "data-key":"pace:account:" + a.id,
                            onchange:e => change(a.id, e.target.checked)}),
                        h("span", null, h("span.pace-identity", null, QB.name(name), a.plan && h("small.muted", null, a.plan)),
                            goals.get(a),
                            note && h("small.pace-limit", null, note),
                            target(a) && a.pace_status !== "manual" && h("small", {class:a.pace_status === "stopped" ? "pace-limit" : "muted"}, last(a))));
                })),
            !available.length && h("small.muted", null, t("활성 Codex 계정이 없습니다.","No active Codex accounts.")));
        // 날짜를 입력하는 동안 초점과 캐럿을 유지하고 목표만 다시 계산한다.
        return {node, preview(p) {
            for (const [a,line] of goals) {
                const preview = QB.drafts.has(key) || (reapply && reserveOption(p) && !reserveUntil(a));
                const winner = preview ? priority(a,p) : priority(a);
                const text = [winner,goal(a,p,preview)].filter(Boolean).join(" · ");
                line.textContent = preview && text && (winner || reserveOption(p)) ? t("적용 시 ","On apply · ") + text : text;
                line.className = "pace-goal " + (deadlineIssue(a,p) ? "pace-limit" : "muted");
            }
        }};
    };

    let pending = false;
    const settings = state => {
        const saved = state.settings.codex_pace;
        if (!saved) return null;
        const title = h("h3", null, icon("activity"), t("Codex 속도 조절","Codex speed control"));
        const runtime = state.runtime?.codex_pace;
        if (!runtime) return h("section.sec", {id:"s-pace"}, title,
            h("p.note", null, t("실행 중인 설정을 읽지 못했습니다. 새로고침해 주세요.","Current settings unavailable. Refresh to check again.")));
        const current = active(runtime);
        const previous = active(saved);
        const expired = !previous && saved.mode !== "off";
        const mismatch = !same(previous || off(), current || off());
        const paused = suspended(state);
        const reapply = mismatch || stopped(state) > 0;
        const accounts = QB.accountsForDisplay(state, "codex");
        const canExtend = state.runtime.pace_grace_secs === grace;
        const base = form(saved, runtime, state.runtime.pace_grace_secs);
        const draft = () => QB.drafts.get(key) ?? base;
        const editing = QB.drafts.has(key);
        const d = draft();
        const enabled = d.mode !== "off";
        const balance = d.mode === "balance";
        const showReserve = enabled && reserveOption(base) && reserveOption(d);
        const problemFor = value => reserveOption(value) !== reserveOption(base) || (value.after_goal && !canExtend)
            ? t("코어가 바뀌었습니다. 취소한 뒤 다시 설정하세요.", "The core changed. Cancel your edits and start again.")
            : issues(value, accounts, saved);
        const common = QB.sharedReset(state, "codex") / 1000;
        watch(current?.until);
        watch(previous?.until);
        const reset = () => {
            QB.drafts.delete(key);
            QB.redraw();
            document.querySelector('#s-pace [aria-pressed="true"]')?.focus();
        };
        const set = (change, redraw = true) => {
            const next = {...draft(), ...change};
            if (same(request(next), request(base)) && !mismatch) QB.drafts.delete(key);
            else QB.drafts.set(key, next);
            if (redraw) QB.redraw();
        };
        const save = async () => {
            if (pending || (!reapply && !QB.drafts.has(key)) || problemFor(draft())) return sync();
            const sent = draft(), value = request(sent);
            pending = true;
            sync();
            const reply = await QB.run("codex_pace", value, null, {draft:QB.drafts.has(key) ? key : undefined});
            pending = false;
            if (!reply) return QB.redraw();
            if (!same(value, reply.state?.settings.codex_pace) || !same(value, reply.state?.runtime?.codex_pace)) {
                QB.redraw();
                return QB.notice(t("속도 조절이 적용됐는지 확인하지 못했습니다. 새로고침해 주세요.",
                    "Could not verify speed control. Refresh to check the running settings."), "bad");
            }
            if (QB.drafts.get(key) === sent || !QB.drafts.has(key)) reset();
            else {
                if (QB.drafts.has(key)) QB.drafts.mark(key);
                QB.redraw();
            }
            const warning = stoppedNotice(reply.state);
            if (warning) return QB.notice(warning, "bad");
            QB.notice(value.mode === "off"
                ? t("조절을 껐습니다. 계정별 고정이 없으면 다음 요청부터 CLI 설정을 따릅니다.",
                    "Speed control is off. The next request follows the CLI unless an account override is active.")
                : t("선택한 계정의 다음 요청부터 판단합니다.", "Applies from the next request on each selected account."));
        };
        const choose = QB.choices(t("조절 방식","Mode"), [
            ["off",modeName("off")], ["balance",modeName("balance"),"target"], ["boost",modeName("boost"),"zap"]
        ], d.mode, mode => set({mode}), {key:"pace", wrap:true});
        const help = balance && showReserve && d.use_reserve ? t("마감까지 구독량을 쓰도록 표준과 Fast를 오갑니다. 계정별 마감이나 공통 일정이 더 이르면 그 시각을 기준으로 합니다.",
            "Switches between Standard and Fast to use the subscription quota by the deadline. Earlier account or planned reset times take priority.")
            : balance ? t("마감 때 남겨 둘 양에 맞춰 표준과 Fast를 오갑니다. 계정별 마감이나 공통 일정이 더 이르면 그 시각을 기준으로 합니다.",
            "Switches between Standard and Fast to reach the reserve by the deadline. Earlier account or planned reset times take priority.")
            : enabled ? t("지원하는 모든 구독 요청을 Fast로 보냅니다. 종료 전에 한도를 다 쓸 수 있습니다.",
                "Requests Fast for every eligible subscription request. You may run out before the end time.")
            : t("밸런스는 마감에 맞춰 소진 속도를 조절하고, 부스트는 가능한 모든 요청을 Fast로 보냅니다.",
                "Balance adjusts usage toward a deadline. Boost requests Fast whenever eligible.");
        const warn = h("small.effect.bad", {role:"status", id:"pace-error"});
        const preview = h("small.pace-end-preview", null);
        const scope = enabled ? accountList(accounts, d.accounts, set, reapply) : null;
        const apply = button("", save, {kind:"primary", key:"pace:save"});
        const reserveTitle = t("구독량 사용 범위","Subscription quota");
        const reserve = showReserve && QB.choices(reserveTitle,
            [["use",t("예약분까지 사용","Use reserves")],["keep",t("계정 정책 유지","Follow account rules")]],
            d.use_reserve ? "use" : "keep", v => set({use_reserve:v === "use"}), {key:"pace-reserve", wrap:true});
        if (showReserve) {
            reserve.setAttribute("aria-describedby", "pace-reserve-note");
            apply.setAttribute("aria-describedby", "pace-reserve-note");
        }
        const cancel = button(t("취소","Cancel"), reset, {key:"pace:cancel"});
        const action = h("div.inline.pace-actions", null, cancel, apply, warn);
        const currentText = h("small.muted", null, t("현재 설정 · ","Currently · "), summary(current));
        const sync = () => {
            const problem = problemFor(draft());
            const changed = QB.drafts.has(key);
            const plan = request(draft());
            preview.className = draft().after_goal ? "pace-end-preview grace" : "pace-end-preview";
            preview.textContent = draft().after_goal && enabled && Number.isSafeInteger(plan.until)
                ? t(`최종 종료 ${when(plan.until)}`, `Stops by ${when(plan.until)}`) : draft().date.replace("T"," ");
            scope?.preview(request(draft()));
            currentText.hidden = paused || (!changed && !mismatch);
            action.hidden = !changed && !reapply;
            cancel.hidden = !changed;
            cancel.disabled = pending;
            apply.disabled = !!problem || pending;
            apply.querySelector("span").textContent = pending ? t("저장 중…","Saving…")
                : !changed && enabled && reapply ? t("다시 적용","Reapply")
                : enabled ? t("속도 조절 적용","Apply speed control") : t("속도 조절 끄기","Turn off speed control");
            warn.textContent = problem;
            warn.hidden = !problem;
        };
        sync();
        return h("section.sec", {id:"s-pace"}, title,
            QB.row([icon("terminal"), paused && !editing ? t("저장한 방식","Saved mode") : t("조절 방식","Mode")], [choose, currentText,
                paused && h("p.pace-limit", null, t("저장한 계획이 중지됐습니다. 코어를 다시 시작한 뒤에는 계획을 다시 적용해야 합니다.",
                    "The saved plan is stopped. Reapply it after restarting the core.")),
                expired && !editing && h("small.muted", null, t(`${when(saved.until)}에 종료됨`, `Ended ${when(saved.until)}`))], help, {show:true}),
            balance && QB.row([icon("fast"), t("CLI Fast도 표준으로 낮추기","Allow slowing CLI Fast to Standard")],
                QB.toggle(t("CLI Fast도 표준으로 낮추기","Allow slowing CLI Fast to Standard"), d.slow_fast,
                    slow_fast => set({slow_fast}), {key:"pace:slow"}),
                !d.slow_fast && t("CLI의 Fast는 유지합니다. 마감 전에 한도를 다 쓸 수 있습니다.",
                    "Keeps Fast when requested by the CLI. You may run out early."), {show:true}),
            enabled && QB.row([icon("shield"), t("계정 고정과 겹칠 때","When an override is set")],
                QB.choices(t("적용 순서","Priority"), [["global",t("전역 우선","Global first")],["account",t("계정 우선","Account first")]],
                    d.account_first ? "account" : "global", v => set({account_first:v === "account"}), {key:"pace-priority", wrap:true}),
                d.account_first ? t("고정한 속도를 유지합니다. 밸런스는 같은 마감의 실측 사용량을 반영합니다.",
                    "Keep account overrides. Balance factors in measured usage for the same deadline.")
                    : t("선택한 계정만 조절합니다. 종료 후 유효한 고정은 다시 적용됩니다.",
                        "Control selected accounts only. Unexpired overrides resume when control ends."), {show:true}),
            enabled && QB.row([icon("clock"), t("소진 목표 · 이 PC 기준","Usage target · local time")],
                h("div.inline", null, h("input", {type:"datetime-local", "data-key":"pace:date",
                    "aria-label":t("소진 목표 · 이 PC 기준","Usage target · local time"), "aria-describedby":"pace-error", value:d.date,
                    oninput:e => { set({date:e.target.value}, false); sync(); }}), preview,
                common * 1000 > QB.now() && button(t(`공통 시각 ${when(common)} 복사`, `Use planned reset · ${when(common)}`),
                    () => set({date:localDate(common), until:common}), {key:"pace:copy", kind:"small"})),
                t("공통 일정을 바꿔도 지정한 시각은 바뀌지 않습니다.", "Changing the planned reset does not change this time.")),
            enabled && canExtend && QB.row([icon("clock"), t("리셋이 늦어지면 3시간 더 유지","Allow 3 extra hours if the reset is late")],
                QB.toggle(t("리셋이 늦어지면 3시간 더 유지","Allow 3 extra hours if the reset is late"), !!d.after_goal,
                    after_goal => set({after_goal}), {key:"pace:grace"}),
                d.after_goal ? t("같은 한도 회차에서만 선택한 모드와 사용 범위를 유지합니다. 먼저 리셋된 계정은 즉시 제외합니다.",
                    "Keep the selected mode and quota rules for this window only. Each account stops on reset.")
                    : t("목표 시각에 조절을 끝냅니다.", "Stop at the target time."), {show:true}),
            enabled && QB.row([icon("users"), t("대상 계정","Included accounts")],
                scope.node,
                t("요청을 맡은 계정 기준입니다. 새로 추가한 계정은 직접 선택해야 합니다.",
                    "Based on the account handling each request. New accounts must be selected separately."), {show:true}),
            showReserve && QB.row([icon("layers"), reserveTitle], [reserve,
                h("p.note", {id:"pace-reserve-note", class:d.use_reserve ? "pace-limit" : "", role:"status"}, reserveHelp(d.use_reserve))]),
            (enabled || editing || expired || mismatch) && QB.row([icon("info"), t("적용 안내","Before applying")],
                [enabled && h("p.note", null, t("한도 보호나 유료 크레딧 위험이 있으면 자동 가속하지 않습니다. 실제 가속은 보장되지 않으며 초과 차감이 생길 수 있습니다.",
                    "Quota protection or paid credit risk can block automatic boosts. Faster responses are not guaranteed. Overage charges are still possible.")),
                !enabled && current?.use_reserve && h("p.note", null, t("조절을 끄면 계정에 저장한 유연·고정 설정을 다시 적용합니다.",
                    "Turning off control restores each account’s flexible and fixed reserve rules.")),
                action]));
    };
    QB.codexPace = {active, form, request, same, issues, policy, target, suspended, modeName, last,
        goal, reserveUntil, reserveFloor, reserveHelp, afterOverride, priority, overrideNote, held, stoppedNotice, watch, open, link, settings};
})();
