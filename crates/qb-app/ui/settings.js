"use strict";
// Settings that apply to everything. One account's settings are on that account's screen.
(() => {
    const {t, h, icon, button} = QB;
    const change = (op, values, done = t("저장했습니다.","Saved."), draft) => QB.run(op, values, done, {draft});
    const numberRow = (label, field, {min, max, unit, note, op = "placement", done, step}) => {
        const key = `set:${field}`;
        const saved = String(QB.state.settings[field]);
        const good = v => (step ? /^\d+(\.\d+)?$/ : /^\d+$/).test(v) && Number(v) >= min && Number(v) <= max;
        const save = button(t("저장","Save"), async () => { const v = QB.drafts.get(key); if (await change(op, {[field]:Number(v)}, done, key)) { QB.drafts.delete(key); QB.redraw(); } }, {kind:"primary", key:`${key}:save`});
        const undo = button(t("되돌리기","Undo"), () => { QB.drafts.delete(key); QB.redraw(); }, {key:`${key}:undo`});
        const warn = h("small.effect.bad", {role:"alert"});
        const sync = () => { const v = QB.drafts.get(key); save.hidden = undo.hidden = v === undefined; save.disabled = v !== undefined && !good(v); warn.textContent = v !== undefined && !good(v) ? step ? t(`${min}에서 ${max} 사이의 수를 넣으세요.`, `Enter a number from ${min} to ${max}.`) : t(`${min}에서 ${max} 사이의 정수를 넣으세요.`, `Enter a whole number from ${min} to ${max}.`) : ""; };
        const input = QB.number(key, QB.drafts.get(key) ?? saved, {unit, step, label:label[1], oninput:e => { const v = e.target.value.trim(); if (v === saved) QB.drafts.delete(key); else QB.drafts.set(key, v); sync(); }});
        sync();
        const running = QB.state.runtime_mismatch && QB.state.runtime?.[field];
        return QB.row(label, h("div.inline", null, input, undo, save, warn, running !== false && running !== undefined && running !== null && String(running) !== saved && h("small.badtext", null, t(`실행 중인 값 ${running}`, `running with ${running}`))), note);
    };
    const resetRow = (provider, at) => {
        const field = provider + "_reset_at", key = "set:" + field;
        const name = QB.words.provider(provider);
        const date = new Date(at * 1000);
        const saved = at && Number.isFinite(date.getTime()) ? new Date(date.getTime() - date.getTimezoneOffset()*60000).toISOString().slice(0,16) : "";
        const label = t(`${name} 공통 초기화 예정 · 이 PC 기준`, `Planned ${name} reset · local time`);
        const running = QB.state.runtime?.[field] ?? at;
        const clock = h("small.reset-preview");
        const seconds = () => Date.parse(input.value)/1000;
        const submit = async value => {
            const draft = QB.drafts.get(key);
            if (await change("placement", {[field]:value}, undefined, draft === undefined ? undefined : key)) {
                if (draft === QB.drafts.get(key)) QB.drafts.delete(key);
                QB.redraw();
            }
        };
        const save = button(t("저장","Save"), () => { sync(); if (!save.disabled) return submit(seconds()); }, {kind:"primary", key:key+":save"});
        const undo = button(t("되돌리기","Undo"), () => { QB.drafts.delete(key); QB.redraw(); }, {key:key+":undo"});
        const warn = h("small.effect.bad", {role:"alert"});
        const sync = () => {
            save.hidden = undo.hidden = !QB.drafts.has(key);
            const left = seconds() - QB.now()/1000;
            const preview = !save.hidden;
            const time = preview ? seconds() : at;
            clock.replaceChildren();
            if (time > QB.now()/1000 && (!preview || left <= 366*86400)) {
                if (preview) clock.append(t("저장하면 ", "After saving · "));
                clock.append(QB.resetCountdown(time * 1000));
            } else if (!preview && at > 0) {
                clock.append(t("지난 시각 · 적용 안 함","Expired · inactive"));
            }
            if (running > QB.now()/1000 && (preview || running !== at)) {
                clock.append(h("span.muted", null, t("현재 적용 중 · ", "In effect · "), QB.fmt.whenLong(new Date(running*1000).toISOString())));
            } else if (running !== at && running <= QB.now()/1000) {
                clock.append(h("span.badtext", null, t("현재 적용 중인 시각 없음","No shared reset in effect")));
            }
            save.disabled = !(left > 0 && left <= 366*86400);
            warn.textContent = !save.hidden && save.disabled ? t("앞으로 366일 이내의 시각을 입력하세요.", "Choose a future time within 366 days.") : "";
        };
        const input = h("input", {type:"datetime-local", "data-key":key, "aria-label":label, value:QB.drafts.get(key) ?? saved,
            oninput:e => {
                if (e.target.value === saved) QB.drafts.delete(key);
                else QB.drafts.set(key, e.target.value);
                sync();
            }});
        sync();
        return QB.row([icon("clock"), label], h("div.inline", null, input, undo, save,
            at > 0 && button(t("해제","Clear"), () => submit(0), {key:key+":clear"}), warn,
            clock),
            provider === "codex" && QB.state.settings.codex_pace
                ? t("새 대화 배정, 예상 소진량과 밸런스에 반영합니다. 계정별 마감이 더 이르면 그 시각을 우선합니다. 한도를 초기화하거나 리셋권을 쓰지 않습니다.",
                    "Used for new chats, estimates and Balance. An earlier account deadline takes priority. This does not reset limits or redeem credits.")
                : t("계정별 마감이 더 이르면 그 시각을 우선합니다. 새 대화 배정과 예상 소진량에만 반영되며, 한도를 초기화하거나 리셋권을 쓰지 않습니다.", "An earlier account deadline takes priority. Used for new chats and estimates only. This does not reset limits or redeem credits."));
    };
    const preview = s => {
        const line = (name, left, reset) => { const bar = h("div.bar.ok", null, h("i.fill", {vars:{"--v":`${left}%`}})); const text = h("span.ptext", null, h("b", null, `${name} ${left}%`), h("small", null, reset));
            return h("div.pline", {class:s.limit_text === "above" ? "above" : "inline-text"}, text, bar); };
        return h("div.preview", {role:"img", "aria-label":t("트레이 미리보기","Tray preview")}, h("small", null, t("트레이 예시","Tray sample")), h("div.plines", {class:s.limit_layout}, line(t("5시간","5-hour"), 77, "18:00"), line(t("주간","Weekly"), 45, t("금 09:00","Fri 09:00"))));
    };
    QB.pages.settings = state => {
        const s = state.settings;
        const on = state.keys.filter(k => k.enabled).length;
        const auto = state.accounts.filter(a => a.reset?.auto?.enabled).length;
        const ra = state.reset_auto;
        const autoLog = ra?.events || [];
        const whose = e => { const a = state.accounts.find(x => x.id === e.account); return a ? [QB.name(a.name), " "] : e.account ? t("이전 계정 ","Previous account ") : ""; };
        const keep = state.accounts.filter(a => a.reserve_5h || a.reserve_7d).length;
        return h("div.page.narrow.settings", null, h("div.toolbar", null, h("h1", null, t("설정","Settings")), h("p.muted", null, t("모든 계정에 공통","For every account"))),
            h("section.sec", {id:"s-placement"}, h("h3", null, icon("chatplus"), t("새 대화 맡기기","Placing new conversations")),
                ...["codex", "claude"].map(provider => {
                    const at = s[provider + "_reset_at"];
                    return Number.isSafeInteger(at) && resetRow(provider, at);
                }),
                numberRow([icon("layers"), t("한 계정에 동시에 맡길 대화 수","Conversations at once per account")], "spread_threshold", {min:1, max:999, unit:t("개",""), note:t("이만큼 차면 새 대화를 여유 있는 다른 계정에 먼저 맡깁니다. 막는 한도는 아닙니다.","Once this many are running, new conversations prefer an account with room. It is not a hard cap.")}),
                numberRow([icon("fast"), t("주간 한도를 거의 다 쓴 계정은 미루기","Hold back accounts near their weekly limit")], "gate_weekly_pct", {min:0, step:true, max:s.gate_weekly_pct_max, unit:"%", note:t(`초기화 때까지 이만큼 쓸 것으로 예상되면, 새 대화는 다른 계정에 먼저 맡깁니다. 초기화가 가까우면 최대 ${s.gate_weekly_pct_max}%까지 늦춥니다.`,`If an account is expected to use this much by its reset, new conversations prefer another. Near the reset this rises to at most ${s.gate_weekly_pct_max}%.`)}),
                QB.row([icon("shield"), t("계정마다 남겨 둘 양", "Amount kept per account")], h("span", null, keep ? t(`계정 ${keep}개에 설정함`,`Set on ${QB.count(keep, "account")}`) : t("설정한 계정 없음","Not set")), t("‘계정’에서 계정을 고르면 남은 사용량 옆에서 바꿀 수 있습니다.","Choose an account under Accounts; it is next to the usage left."))),
            QB.codexPace.settings(state),
            h("section.sec", {id:"s-display"}, h("h3", null, icon("monitor"), t("화면","Display")),
                QB.row([icon("lang"), t("언어", "Language")], QB.choices(t("언어","Language"), [["ko","한국어"],["en","English"]], state.language, v => change("display", {language:v}), {key:"lang"})),
                QB.row([icon("palette"), t("테마", "Theme")], QB.choices(t("테마","Theme"), [["system",t("Windows 설정","Windows setting"),"monitor"],["light",t("밝게","Light"),"sun"],["dark",t("어둡게","Dark"),"moon"]], state.theme, v => change("display", {theme:v}), {key:"theme"})),
                QB.row([icon("rows"), t("트레이의 한도 배치", "Limits in the tray")], QB.choices(t("트레이의 한도 배치","Limits in the tray"), [["stacked",t("위아래","Stacked"),"rows"],["side",t("좌우","Side by side"),"columns"]], s.limit_layout, v => change("tray_limits", {limit_layout:v}), {key:"layout"})),
                QB.row([icon("textline"), t("트레이의 글자와 막대", "Text and bar in the tray")], QB.choices(t("트레이의 글자와 막대","Text and bar in the tray"), [["inline",t("한 줄","One line"),"line"],["above",t("글자 아래 막대","Bar below text"),"above"]], s.limit_text, v => change("tray_limits", {limit_text:v}), {key:"text"})),
                preview(s),
                QB.row([icon("eyeoff"), t("계정 이름 가리기", "Hide account names")], QB.toggle(t("계정 이름 가리기", "Hide account names"), s.private_names, on => change("privacy", {private_names:on}), {key:"private"}),
                    t("트레이, 이 창, 알림에서 ‘m***r***’처럼 구별에 필요한 글자만 보입니다. 계정마다 한 번 정한 모양은 바뀌지 않아, 화면 사진을 여러 장 모아도 더 드러나지 않습니다.", "The tray, this window and alerts show only the characters that tell accounts apart, like ‘m***r***’. Each account keeps the same form for good, so many screenshots reveal no more than one."))),
            h("section.sec", {id:"s-alerts"}, h("h3", null, icon("bell"), t("알림","Alerts")),
                numberRow([icon("chatplus"), t("새 대화가 갑자기 늘면 알림","Alert when new conversations surge")], "burst_new_sessions", {op:"notifications", min:0, max:4294967295, unit:t("개부터",""), note:t("한 프로그램이 10분 동안 시작한 새 대화 수로 셉니다. 0이면 알리지 않습니다. 한도 소진과 다시 로그인 알림은 늘 옵니다. 일시정지하거나 끈 계정은 알리지 않습니다.","Counted per client over 10 minutes. 0 turns this alert off. Limit and sign-in alerts always come. Paused and turned-off accounts send none.")})),
            h("section.sec", {id:"s-stop"}, h("h3", null, icon("stop"), t("한꺼번에 멈추기","Stop everything")),
                QB.row([icon("key"), t("Claude API 키", "Claude API keys")], h("div.inline", null, state.keys_unreadable ? h("span.badtext", null, t("키 저장소를 읽지 못함","The key storage cannot be read")) : h("span", null, on ? t(`${on}개 켜짐`,`${on} on`) : t("켜진 키 없음","None on")), button(t("모든 API 키 끄기","Turn off all API keys"), () => change("keys_disable_all", {}, t("모든 API 키를 껐습니다. 이미 보낸 요청은 취소되지 않습니다.","All API keys are off. Requests already sent are not cancelled.")), {key:"stop:keys", disabled:!on && !state.keys_unreadable, kind:"danger"}))),
                QB.row([icon("ticket"), t("리셋권 자동 사용", "Automatic reset credits")], h("div.inline", null, h("span", null, auto ? t(`계정 ${auto}개에서 켜짐`,`On for ${QB.count(auto, "account")}`) : t("켜진 계정 없음","None on")), button(t("자동 사용 모두 중지","Stop all automatic use"), () => change("reset_auto", {action:"stop_all"}, t("자동 사용을 모두 중지했습니다. 이미 보낸 요청은 취소되지 않습니다.","All automatic use is stopped. A request already sent is not cancelled.")), {key:"stop:reset", kind:"danger"}),
                    ra?.warning && h("small.badtext", {role:"alert"}, QB.autoEvent(ra.warning), ra.blocked_until && t(` · ${QB.fmt.whenLong(ra.blocked_until)}부터 다시 켤 수 있음`,` · can be turned on again after ${QB.fmt.whenLong(ra.blocked_until)}`))),
                    t("‘계정’에서 계정을 고르면 리셋권 항목에서 켤 수 있습니다.","To turn it on, choose an account under Accounts and see Reset credits.")),
                autoLog.length > 0 && h("details", {"data-key":"autolog"}, h("summary", null, t(`자동 사용 기록 ${autoLog.length}건`,`${QB.count(autoLog.length, "record")} of automatic use`)),
                    h("ul", null, autoLog.map(e => h("li", null, h("time", {datetime:e.at}, QB.fmt.when(e.at)), " ", whose(e), QB.autoEvent(e.kind)))))),
            h("section.sec", {id:"s-files"}, h("h3", null, icon("folder"), t("파일과 버전","Files and version")),
                QB.row([icon("file"), t("설정 파일", "Settings file")], button(t("메모장으로 열기","Open in Notepad"), () => QB.run("open_file", {which:"config"}, t("설정 파일을 열었습니다.","Opened the settings file.")), {icon:"file", key:"file:config"}), h("span.mono", null, "config.toml")),
                QB.row([icon("folder"), t("기록 폴더", "Log folder")], button(t("탐색기로 열기","Open in Explorer"), () => QB.run("open_file", {which:"logs"}, t("기록 폴더를 열었습니다.","Opened the log folder.")), {icon:"folder", key:"file:logs"})),
                state.core_version !== state.version && QB.row([icon("info"), t("코어 버전", "Core version")], h("span.mono", null, state.core_version || t("확인 불가", "Unavailable"))),
                QB.row([icon("info"), state.core_version === state.version ? t("버전", "Version") : t("앱 버전", "App version")], h("span.mono", null, state.version), t("이 창을 닫아도 quota-baton은 트레이에서 계속 일합니다. 종료는 트레이에서 합니다.","quota-baton keeps running in the tray after this window closes. Quit it from the tray.")), QB.row([icon("palette"), t("아이콘", "Icons")], h("span", null, "Lucide · ISC License"))));
    };
})();
