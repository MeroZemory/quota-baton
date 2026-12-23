"use strict";
// Activity: what happened, newest first, grouped by day.
(() => {
    const {t, h, icon, button, fmt} = QB;
    const view = {kind:"notable", days:2, search:""};
    QB.pick = v => typeof v === "string" ? v : v[QB.lang] || v.ko;
    const tags = {limit:["ban","limit"], keep:["shield","warn"], move:["move","use"], credits:["coins","warn"], reset:["refresh","plain"], rate:["clock","off"], settings:["info","off"], token:["login","off"], task:["alert","bad"]};
    // The groups are the host's, so its counts are for exactly these.
    const fits = (e, k) => k === "all" || (k === "notable" ? e.notable : e.category === k);
    const words = e => { const a = QB.state.accounts.find(x => x.id === e.account);
        return [QB.pick(e.title), QB.pick(e.body), e.account, a && QB.nameText(a.name), a?.name.email, e.conversation, e.conversation_label, ...(e.moved || []).flatMap(m => [m.conversation, m.label])].filter(Boolean).join("\n"); };
    QB.eventRow = (e, i, all, short) => h("details.event", {"data-key":`event:${e.at}:${e.tag}`}, h("summary", null, h("time", {datetime:e.at}, short ? fmt.time(new Date(e.at)) : fmt.when(e.at)), h("span.dot", {class:tags[e.tag]?.[1] || "off"}, icon(tags[e.tag]?.[0] || "info")), h("span.etitle", null, QB.pick(e.title)), icon("down", "caret")),
        h("div.ebody", null, h("p", null, QB.pick(e.body)), e.moved?.length > 0 && h("p.links", null, e.moved.map(m => h("button.link", {type:"button", "data-key":`moved:${e.at}:${m.conversation}`, onclick:() => QB.go({page:"conversations", conversation:m.conversation})}, m.label))), (e.account || e.conversation) && h("p.links", null, e.account && QB.state.accounts.some(a => a.id === e.account) && button(t("계정 보기","Open account"), () => QB.go({page:"accounts", account:e.account}), {icon:"users", kind:"small", key:`eacct:${e.at}:${e.tag}`}),
            e.conversation && button(t("대화 보기","Open conversation"), () => QB.go({page:"conversations", conversation:e.conversation}), {icon:"chat", kind:"small", key:`econv:${e.at}:${e.tag}`}))));
    QB.pages.activity = () => {
        const body = h("div.log", null);
        const bar = h("div.toolbar");
        const load = () => QB.load({slot:"activity", id:view.days, node:body, read:() => QB.api.activity({days:view.days}), draw, failed:again => body.replaceChildren(QB.loadFailed(again))});
        const draw = ({rows, counts, truncated}) => {
            const kinds = [["notable",t("중요한 일","Important")],["tasks",t("할 일","Needs you")],["moves",t("한도와 계정 이동","Limits and switches")],["pacing",t("속도 조절","Slowdowns")],["credits",t("크레딧","Credits")],["tokens",t("로그인","Sign-in")],["all",t("모두","All")]];
            const back = document.activeElement?.dataset?.key;
            const caret = document.activeElement?.selectionStart;
            bar.replaceChildren(h("h1", null, t("기록","Activity")), QB.choices(t("종류","Kind"), kinds.map(([k, text]) => [k, text, ({notable:"star",tasks:"alert",moves:"move",pacing:"clock",credits:"coins",tokens:"login",all:"rows"})[k], counts[k] ?? 0]), view.kind, v => { view.kind = v; load(); }, {key:"ekind", wrap:true}),
                h("label.select", null, h("span.sr", null, t("기간","Period")), h("select", {"data-key":"edays", onchange:e => { view.days = Number(e.target.value); load(); }}, [[1,t("오늘","Today")],[2,t("최근 2일","Last 2 days")],[7,t("최근 7일","Last 7 days")]].map(([v, text]) => h("option", {value:v, selected:v === view.days}, text)))),
                h("label.search", null, icon("search"), h("span.sr", null, t("기록 검색","Search activity")), h("input", {type:"search", id:"search", "data-key":"search", value:view.search, placeholder:t("기록 검색","Search activity"), oninput:e => { view.search = e.target.value; load(); }})));
            if (back) { const el = bar.querySelector(`[data-key="${CSS.escape(back)}"]`); el?.focus(); if (el?.type === "search") el.setSelectionRange(caret, caret); }
            const needle = view.search.trim().toLocaleLowerCase();
            const shown = rows.filter(e => fits(e, view.kind) && (!needle || words(e).toLocaleLowerCase().includes(needle)));
            let day = "";
            const out = [];
            for (const e of shown) {
                const d = new Date(e.at).toLocaleDateString(QB.locale(), {month:"long", day:"numeric", weekday:"long"});
                if (d !== day) { out.push(h("h2.over", null, d)); day = d; }
                out.push(QB.eventRow(e, 0, null, true));
            }
            body.replaceChildren(...(out.length ? out : [h("p.none", null, needle ? t(`“${view.search}”와 맞는 기록이 없습니다.`, `Nothing matches “${view.search}”.`) : t("이 기간에는 해당하는 기록이 없습니다.", "Nothing of this kind in this period."))]), ...(truncated ? [h("p.note", null, t("보관 한도 때문에 일부만 표시합니다.", "Only part is shown because of the retention limit."))] : []));
        };
        load();
        return h("div.page.narrow", null, bar, body);
    };
})();
