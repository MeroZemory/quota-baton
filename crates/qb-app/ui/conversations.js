"use strict";
// Conversations: a table; the selected one opens beside it.
(() => {
    const {t, h, icon, button, fmt} = QB;
    const W = QB.words;
    const view = {provider:"all", range:"all", group:false, search:"", sort:"last", down:true, account:null, order:[], touched:0};
    // Rows hold still while someone is pointing at them, as in the old table.
    const hold = () => { view.touched = Date.now(); };
    QB.talkDot = c => h("i.tdot", {class:c.inflight ? "run" : c.waiting ? "wait" : c.active ? "live" : "idle", "aria-hidden":"true"});
    // How long the oldest running request has taken, from one minute on.
    const since = (c, end = "") => { const ms = QB.now() - new Date(c.inflight.since ?? NaN); return ms >= 60000 ? ` ${fmt.span(ms)}${end}` : ""; };
    // An incomplete count is not zero: it is not known.
    const asked = c => c.requests_today === null ? "—" : fmt.num(c.requests_today);
    const askedToday = c => c.requests_today === null ? t("오늘 요청 —","requests today —") : t(`오늘 요청 ${asked(c)}건`, `${QB.count(asked(c), "request")} today`);
    QB.talkState = c => c.waiting?.kind === "rate" ? t("요청 간격 조절 중", "slowed down") : c.waiting ? (c.waiting.until ? t(`${fmt.when(c.waiting.until)} 초기화까지 대기`, `waiting until ${fmt.when(c.waiting.until)}`) : t("초기화 확인 중", "checking the reset"))
        : c.inflight ? t(`요청 ${c.inflight.requests}건 처리 중${since(c, "째")}`, `${QB.count(c.inflight.requests, "request")} running${since(c)}`) : c.inflight_known === false || c.waiting_known === false ? t("지금 상태 확인 전", "state not known yet") : fmt.ago(c.last_used_at);
    // Both outcomes are always in view; the chosen one is filled and says its name.
    const onLimit = (c, wide) => c.urgent === null ? h("span.muted", null, t("확인 전","Unknown"))
        : h("div.choices.onlimit", {role:"group", "aria-label":t(`${c.label}: 5시간 한도에 걸리면`, `${c.label}: at the 5-hour limit`)}, [[false, "hourglass", t("기다림","Wait"), "wait"], [true, "move", t("이동","Switch"), "urgent"]].map(([on, glyph, word, key]) =>
            h("button", {type:"button", "data-key":`${key}:${c.id}`, "aria-pressed":String(c.urgent === on), "aria-label":on ? t("다른 계정 찾기","Find another account") : t("초기화까지 기다리기","Wait for the reset"), title:on ? t("다른 계정 찾기","Find another account") : t("초기화까지 기다리기","Wait for the reset"), disabled:c.urgent_pending,
                onclick:() => c.urgent !== on && QB.run("conversation_urgent", {id:c.id, action_id:c.action_id, on},
                    on ? t("5시간 한도에 걸리면 바로 다른 계정을 찾습니다.", "At the 5-hour limit it looks for another account.") : t("5시간 한도에 걸리면 초기화를 기다립니다.", "At the 5-hour limit it waits for the reset."))}, icon(glyph), (wide || c.urgent === on) && h("span", null, word))));
    const moveNow = (c, only) => c.waiting && !c.urgent && button(t("다른 계정 찾기","Find another"), () => QB.run("conversation_urgent", {id:c.id, action_id:c.action_id, on:true}, t("다음 요청에서 다른 계정을 찾습니다. 옮길 수 없으면 계속 기다립니다.", "The next request looks for another account. It keeps waiting if none can take it.")), {key:`move:${c.id}`, disabled:!c.can_move, kind:"small", icon:"move", only, title:c.can_move ? undefined : t("계정이 고정된 대화라 옮기지 않습니다.","This conversation is pinned to its account.")});
    const notes = c => [c.waiting && t("대기 중","waiting"), c.subagents_today ? t(`하위 에이전트 ${c.subagents_today}개`, QB.count(c.subagents_today, "subagent")) : "", c.moves_today ? t(`오늘 ${c.moves_today}번 옮김`, `switched ${c.moves_today}× today`) : "", c.outside_git ? t("git 저장소 밖","outside a git repository") : ""].filter(Boolean).join(" · ");
    const badges = c => h("span.badges", null, c.subagents_today > 0 && h("span.count", {title:t(`하위 에이전트 ${c.subagents_today}개`, QB.count(c.subagents_today, "subagent"))}, icon("fork"), String(c.subagents_today)),
        c.moves_today > 0 && h("span.count", {title:t(`오늘 ${c.moves_today}번 옮김`, `Switched ${c.moves_today}× today`)}, icon("move"), String(c.moves_today)), h("span.sr", null, `${c.client} ${c.short_id} ${notes(c)}`));
    const within = (c, range) => range === "all" || (range === "active" ? c.active || c.inflight : range === "hour" ? QB.now() - new Date(c.last_used_at) < 3600000 : new Date(c.last_used_at).toDateString() === new Date(QB.now()).toDateString());
    const orders = () => [...columns().filter(c => c[0]).map(([k, text]) => [k, text]), ["status", t("상태","State")], ["client", t("프로그램","Client")], ["notes", t("참고","Notes")]];
    const order = key => { view.touched = 0; if (view.sort === key) view.down = !view.down; else { view.sort = key; view.down = ["last","started","requests","status","notes"].includes(key); } QB.redraw(); };
    const columns = () => [["label", t("대화","Conversation")], ["account", t("계정","Account")], ["model", t("모델","Model")], ["started", t("시작","Started")], ["last", t("마지막 활동","Last activity")], ["requests", t("오늘 요청","Requests")], [null, t("5시간 한도에 걸리면","At the 5-hour limit")]];
    const sorted = rows => {
        const read = {label:c => c.label, account:c => QB.accountName(c.account), model:c => c.model, started:c => c.started_at, last:c => (c.inflight ? "z" : "") + c.last_used_at, requests:c => c.requests_today ?? -1,
            status:c => c.waiting ? 3 : c.inflight ? 2 : c.active ? 1 : 0, client:c => c.client, notes:c => notes(c)}[view.sort];
        if (Date.now() - view.touched < 5000 && view.order.length) { const at = c => (view.order.indexOf(c.id) + 1) || 1e6; return rows.sort((a, b) => at(a) - at(b)); }
        const out = rows.sort((a, b) => (view.sort === "last" ? (b.waiting ? 1 : 0) - (a.waiting ? 1 : 0) : 0) || (read(a) < read(b) ? -1 : read(a) > read(b) ? 1 : 0) * (view.down ? -1 : 1));
        view.order = out.map(c => c.id);
        return out;
    };
    const row = (c, selected) => h("div.crow", {role:"row", class:c.id === selected ? "on" : ""},
        h("div.ctitle", {role:"cell"}, QB.talkDot(c), h("div", null, h("button.link.strong", {type:"button", "data-key":`conv:${c.id}`, "aria-current":c.id === selected ? "true" : undefined, onclick:() => QB.go({page:"conversations", conversation:c.id})}, c.label), badges(c))),
        h("div.c-account", {role:"cell"}, QB.accountLink(c.account)), h("div.c-model", {role:"cell"}, c.model || "—"), h("div.c-start", {role:"cell"}, fmt.when(c.started_at)),
        h("div.c-last", {role:"cell"}, c.waiting && icon("hourglass"), h("span", {title:QB.talkState(c)}, c.waiting?.until ? fmt.when(c.waiting.until) : c.inflight ? t("처리 중","running") + since(c) : QB.talkState(c)), c.id !== selected && moveNow(c, true)), h("div.c-req", {role:"cell"}, h("span", {title:c.counters_complete === false ? t("오늘 기록이 일부 빠져 셀 수 없음","Part of today was not recorded, so the count is unknown") : undefined}, asked(c)), c.failures_today ? h("small.badtext", null, t(` 실패 ${c.failures_today}`, ` ${c.failures_today} failed`)) : ""), h("div.c-limit", {role:"cell"}, onLimit(c)));
    // 이 기간에 아무것도 없으면 마지막 대화와 더 넓게 보는 길을 준다.
    const latest = state => {
        const last = state.conversations.filter(c => (view.provider === "all" || c.provider === view.provider) && (!view.account || c.account === view.account)).reduce((a, b) => !a || b.last_used_at > a.last_used_at ? b : a, null);
        const wide = view.range !== "today" && last && within(last, "today") ? "today" : "all";
        return last && h("div.inline", null, h("span", null, t("마지막 대화: ","Last one: ")), h("button.link", {type:"button", "data-key":"clatest", onclick:() => QB.go({page:"conversations", conversation:last.id})}, last.label), h("span", null, fmt.ago(last.last_used_at)),
            button(wide === "today" ? t("오늘 전체 보기","View all today") : t("연결된 전체 보기","View all connected"), () => { view.range = wide; QB.redraw(); }, {key:"cwide", kind:"small"}));
    };
    const table = (state, route) => {
        const needle = view.search.trim().toLocaleLowerCase();
        const rows = state.conversations.filter(c => (view.provider === "all" || c.provider === view.provider) && (!view.account || c.account === view.account) && within(c, view.range) &&
            (!needle || [c.label, c.id, c.model, c.client, c.account, QB.accountName(c.account), state.accounts.find(a => a.id === c.account)?.name.email].join(" ").toLocaleLowerCase().includes(needle)));
        const head = h("div.crow.chead", {role:"row"}, columns().map(([key, text], i) => h(`div.${["ctitle","c-account","c-model","c-start","c-last","c-req","c-limit"][i]}`, {role:"columnheader", "aria-sort":key === view.sort ? (view.down ? "descending" : "ascending") : undefined},
            key ? h("button.sort", {type:"button", "data-key":`sort:${key}`, onclick:() => order(key)}, text, view.sort === key && icon("down", view.down ? "" : "flip")) : text)));
        const body = view.group ? state.accounts.filter(a => rows.some(c => c.account === a.id)).map(a => [h("div.cgroup", {role:"row"}, h("span", {role:"cell"}, QB.accountLink(a.id), h("small", null, W.state(a.state, a.state_text)[0]))), sorted(rows.filter(c => c.account === a.id)).map(c => row(c, route.conversation))]) : sorted(rows).map(c => row(c, route.conversation));
        const count = p => state.conversations.filter(c => p === "all" || c.provider === p).length;
        const again = () => QB.redraw();
        return h("div.main-col", null,
            h("div.toolbar", null, h("h1", null, t("대화","Conversations")),
                QB.choices(t("서비스","Provider"), [["all", t("전체","All"), null, count("all")], ["claude","Claude",null,count("claude")], ["codex","Codex",null,count("codex")]], view.provider, v => { view.provider = v; again(); }, {key:"cprov"}),
                h("label.select", null, h("span.sr", null, t("기간","Period")), h("select", {"data-key":"crange", onchange:e => { view.range = e.target.value; again(); }}, [["active",t("활성만","Active only")],["hour",t("최근 1시간","Last hour")],["today",t("오늘","Today")],["all",t("연결된 전체","All connected")]].map(([v, text]) => h("option", {value:v, selected:v === view.range}, text)))),
                h("label.select", null, h("span", null, t("정렬","Sort")), h("select", {"data-key":"csort", onchange:e => order(e.target.value)}, orders().map(([v, text]) => h("option", {value:v, selected:v === view.sort}, text)))),
                h("label.check", null, h("input", {type:"checkbox", "data-key":"cgroup", checked:view.group, onchange:e => { view.group = e.target.checked; again(); }}), t("계정별로 묶기","Group by account")),
                h("label.search", null, icon("search"), h("span.sr", null, t("대화 검색","Search conversations")), h("input", {type:"search", id:"search", "data-key":"search", value:view.search, placeholder:t("이름, 번호, 계정, 모델","Name, number, account, model"), oninput:e => {
                    // 칸은 그대로 두고 목록만 바꾼다. 칸까지 새로 그리면 조합하던 한글이 풀어진다.
                    view.search = e.target.value;
                    const next = table(QB.state, QB.route).querySelector(".ctable");
                    QB.lock(next);
                    document.querySelector(".ctable").replaceWith(next);
                }}))),
            view.account && h("p.filter", null, t("이 계정의 대화만 봅니다: ","Showing only: "), QB.accountLink(view.account), button(t("전체 보기","Show all"), () => { view.account = null; again(); }, {key:"cclear", kind:"small"})),
            h("div.ctable", {onkeydown:e => {
                    if ((e.key !== "ArrowDown" && e.key !== "ArrowUp") || e.target.closest(".chead")) return;
                    const all = [...e.currentTarget.querySelectorAll('[data-key^="conv:"]')];
                    const next = all[all.indexOf(e.target.closest(".crow")?.querySelector('[data-key^="conv:"]')) + (e.key === "ArrowDown" ? 1 : -1)];
                    if (next) { e.preventDefault(); next.focus(); }
                }, onpointermove:hold, onfocusin:hold, role:"table", "aria-label":t("대화 목록","Conversations")}, head, rows.length ? body : h("div.none", null, h("p", null, needle ? t(`“${view.search}”와 맞는 대화가 없습니다.`, `No conversations match “${view.search}”.`)
                : state.conversations.length ? {hour:t("최근 1시간 동안 활동한 대화가 없습니다.","No conversation was active in the last hour."), today:t("오늘 활동한 대화가 없습니다.","No conversation was active today."), active:t("지금 활동 중인 대화가 없습니다.","No conversation is active now.")}[view.range] || t("이 조건에 맞는 대화가 없습니다.", "No conversations match these filters.") : t("아직 연결된 대화가 없습니다. 터미널에서 claude-qb 또는 codex-qb로 시작하세요.", "No conversations yet. Start one in a terminal with claude-qb or codex-qb.")), !needle && view.range !== "all" && latest(state))),
            h("p.legend", null, [["run",t("처리 중","request running")],["live",t("5분 안에 활동","active within 5 min")],["wait",t("초기화 대기","waiting for a reset")],["idle",t("쉬는 중","idle")]].map(([k, text]) => h("span", null, h("i.tdot", {class:k, "aria-hidden":"true"}), text)), state.conversations_truncated && h("span", null, t("최근 2,000개만 표시","latest 2,000 only"))));
    };
    const none = () => h("p.muted", null, t("오늘은 없음", "None today"));
    const panel = c => {
        const more = h("div", null, h("p.muted", null, t("불러오는 중…","Loading…")));
        QB.load({slot:"conversation", id:c.id, node:more, read:() => QB.api.conversation(c.id), failed:again => more.replaceChildren(QB.loadFailed(again)), draw:d => {
            if (d.expired) return more.replaceChildren(h("p", null, t("이 대화는 더 이상 연결되어 있지 않습니다.", "This conversation is no longer connected.")));
            more.replaceChildren(QB.section([icon("move"), t("오늘 쓴 계정", "Accounts used today")], d.timeline.length ? h("ol.moves", null, d.timeline.map((m, i) => h("li", null, h("small", null, fmt.when(m.at)), h("span", null, QB.accountLink(m.account), i === d.timeline.length - 1 && h("small.muted", null, t(" 지금"," now"))), (m.reason || m.cache) && h("small.muted", null, [m.reason, m.cache].filter(Boolean).join(" · "))))) : none()),
                QB.section([icon("history"), t("최근 요청", "Recent requests")], d.requests.length ? h("div.reqs", {role:"table"}, d.requests.map(r => h("div", {role:"row"}, h("span", {role:"cell"}, fmt.when(r.at)), h("span", {role:"cell", class:r.failed ? "badtext" : ""}, r.outcome), h("small.muted", {role:"cell", title:t("걸린 시간","Duration")}, Number.isFinite(r.duration_ms) ? t(`${Math.round(r.duration_ms / 100) / 10}초`, `${Math.round(r.duration_ms / 100) / 10} s`) : "")))) : none()),
                h("section.sec", null, h("details", {"data-key":"conv:facts"}, h("summary", null, t("연결과 기록 정보","Connection and record details")), h("dl.facts", null, d.facts.map(([k, v]) => [h("dt", null, k), h("dd", null, v)]),
                    h("dt", null, t("기록 파일의 session","Session in the log")), h("dd.mono", null, c.id), d.raw_prefix && [h("dt", null, t("원래 세션 ID 앞부분","Original session ID starts")), h("dd.mono", null, d.raw_prefix)]))));
        }});
        const a = QB.state.accounts.find(x => x.id === c.account);
        return h("div.detail", {"data-scroll":"conv"}, QB.backButton(t("대화 목록","Conversations"), {page:"conversations"}),
            h("header.dhead", null, h("div.dtitle", null, h("h1", {tabindex:"-1", id:"detail-title"}, c.label), h("span.chip", {class:c.waiting ? "limit" : c.inflight || c.active ? "use" : "off"}, c.waiting ? t("대기 중","Waiting") : c.inflight ? t("처리 중","Running") : c.active ? t("활성","Active") : t("쉬는 중","Idle")),
                    button(t("닫기","Close"), () => QB.go({page:"conversations"}), {icon:"close", only:true, key:"cclose", kind:"end"})),
                h("p.ids", null, h("span", null, c.client), h("span.mono", null, c.short_id), c.model && h("span", null, c.model)),
                c.waiting && h("div.story", null, h("div", null, h("p.brief", null, icon("hourglass"), h("b", null, c.waiting.kind === "rate" ? t("요청이 몰려 간격을 두고 보내는 중", "Requests are being spaced out") : c.waiting.until ? t(`${fmt.whenLong(c.waiting.until)}까지 대기`, `Waiting until ${fmt.whenLong(c.waiting.until)}`) : t("초기화 시각 확인 중", "Checking when it resets"))), c.waiting.kind !== "rate" && h("p.step", null, icon("refresh"), h("span", null, t("오류로 끝났다면 초기화 뒤 다시 요청", "If it ended in an error, ask again after the reset")))), moveNow(c))),
            h("section.sec", null, QB.row([icon("users"), t("계정", "Account")], h("span", null, QB.accountLink(c.account)), a && a.windows.map(w => `${W.window(w)} ${w.remaining_pct ?? "—"}%`).join(" · ") + t(" 남음"," left")),
                QB.row([icon("hourglass"), t("5시간 한도에 걸리면", "At the 5-hour limit")], onLimit(c, true), t("계정에 남겨 둘 양을 정했다면 거기에 닿을 때도 똑같이 적용됩니다. 받을 계정이 없거나 짧은 시간에 여러 번 옮겼다면, ‘이동’으로 두어도 기다릴 수 있습니다. 주간 한도에 걸리면 이 설정과 관계없이 다른 계정을 찾습니다.", "It also applies when the amount kept on the account is reached. Even with “Switch” it can still wait, if no account can take it or it has switched many times recently. At a weekly limit it always looks for another account.")),
                c.provider === "claude" && c.urgent === false && c.mode !== "strict" && h("p.note", null, t("‘이동’으로 바꿔도 한도에 걸려 멈춘 Claude 대화는 저절로 이어지지 않습니다. 직접 다시 요청하세요.", "Even with “Switch”, a Claude conversation stopped by a limit does not resume by itself. Ask again.")),
                QB.row([icon("activity"), t("활동", "Activity")], h("span", null, QB.talkState(c)), t(`${fmt.whenLong(c.started_at)} 시작 · ${askedToday(c)}`, `started ${fmt.whenLong(c.started_at)} · ${askedToday(c)}`) + (c.failures_today ? t(` · 실패 ${c.failures_today}건`, ` · ${c.failures_today} failed`) : "") + (c.subagents_today ? t(` · 하위 에이전트 ${c.subagents_today}개`, ` · ${QB.count(c.subagents_today, "subagent")}`) : "") + (c.outside_git ? t(" · git 저장소 밖에서 실행", " · running outside a git repository") : ""))),
            more, h("p.note", null, t("대화 내용은 보지도 기록하지도 않습니다.", "The content of conversations is neither read nor recorded.")));
    };
    QB.pages.conversations = (state, route) => {
        if (route.account) { view.account = route.account; delete route.account; }
        const c = route.conversation && state.conversations.find(x => x.id === route.conversation);
        return h("div.convs", {class:c ? "picked" : ""}, table(state, route), c && panel(c), route.conversation && !c && h("div.detail", null, h("p", null, t("이 대화는 더 이상 연결되어 있지 않습니다.", "This conversation is no longer connected."))));
    };
})();
