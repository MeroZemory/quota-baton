"use strict";
// The frame: menu, routing, saving, and keeping the reader's place while data changes.
(() => {
    const {t, h, icon, button, fmt} = QB;
    // Unsaved input, by control group. The host asks before closing while there is any.
    let dirty = false;
    const tell = () => { if (dirty !== QB.drafts.size > 0) { dirty = !dirty; QB.api.act("ui", {dirty}).catch(() => {}); } };
    QB.drafts = new class extends Map {
        // The revision seen when typing started goes with the save, so a change made elsewhere is a conflict, not lost.
        revisions = new Map();
        mark(k) { this.revisions?.set(k, {revision:QB.state.revision, paid_revision:QB.state.paid_revision}); }
        set(k, v) { if (!this.has(k)) this.mark(k); super.set(k, v); tell(); return this; }
        delete(k) { const had = super.delete(k); tell(); return had; }
        clear() { super.clear(); tell(); }
    }();
    QB.state = null;
    QB.route = {page:"accounts"};
    let lost = null;
    let busy = false, queued = null;
    const scrolls = new Map();
    // Where each page was left: scroll, opened rows and the control last used.
    const places = new Map();
    let origin = null; // the page a detail was opened from, when it is another page
    const place = () => ({origin, route:QB.route, main:$("main").scrollTop, window:scrollY, scrolls:new Map([...document.querySelectorAll("[data-scroll],.list")].map(el => [el.dataset.scroll || "list", el.scrollTop])),
        open:[...document.querySelectorAll("details[open][data-key]")].map(d => d.dataset.key), key:document.activeElement?.closest("#main") ? document.activeElement.dataset.key : null});
    const menuName = page => menu().find(m => m[0] === page)[1];
    QB.backButton = (text, route) => button(origin ? menuName(origin.route.page) : text, () => QB.goBack(route), {icon:"back", key:"back", kind:origin ? "backbtn away" : "backbtn"});
    QB.goBack = route => origin ? QB.go(origin.route, false, origin) : QB.go(route);
    const menu = () => [["accounts",t("계정","Accounts")], ["conversations",t("대화","Conversations")], ["usage",t("사용량","Usage")], ["activity",t("기록","Activity")], ["settings",t("설정","Settings")]];
    const $ = id => document.getElementById(id);
    let timer;
    QB.notice = (text, kind = "ok", stay = false) => {
        clearTimeout(timer);
        $("notice").replaceChildren(...(text ? [h("div", {class:kind}, icon(kind === "ok" ? "check" : "alert"), h("span", null, text), kind !== "ok" && button(t("닫기","Close"), () => QB.notice(""), {icon:"close", only:true}))] : []));
        if (text && kind === "ok" && !stay) timer = setTimeout(() => QB.notice(""), 5000);
    };
    const apply = state => {
        // Texts the host has already put in one language arrive as strings, sample data has both.
        for (const a of state.accounts) { a.model_windows = a.windows.filter(w => w.scope === "model"); a.windows = a.windows.filter(w => w.scope !== "model"); }
        // Names that start alike would be cut to the same text: keep the last characters, where they differ, in view.
        for (const a of state.accounts) {
            const main = a.name.main || "";
            const twin = state.accounts.some(b => b !== a && b.provider === a.provider && b.name.main && b.name.main !== main && b.name.main.slice(0, 6).toLocaleLowerCase() === main.slice(0, 6).toLocaleLowerCase());
            a.name.tail = twin && main.length > 14 ? [...main].slice(-6).join("") : "";
        }
        QB.state = state; QB.lang = state.language;
    };
    // One write at a time. A lost answer is never sent again; the state is read instead.
    QB.run = async (op, args, done, {unknown, draft} = {}) => {
        // 앞 요청이 끝나기 전에 누른 것은 버리지 않고 이어서 한다. 같은 것을 두 번 누른 경우만 한 번으로 친다.
        const same = JSON.stringify([op, args]);
        if (busy === same || queued === same) return null;
        if (busy) { queued = same; while (busy) await new Promise(r => setTimeout(r, 30)); queued = null; }
        if (lost && !["keys_disable_all", "key_disable", "open_file", "read"].includes(op)) return null;
        busy = same;
        document.body.classList.add("busy");
        try {
            const paid = op.startsWith("key");
            const r = await QB.api.act(op, {...args, revision:(QB.drafts.revisions.get(draft) || QB.state).revision, paid_revision:paid ? (QB.drafts.revisions.get(draft) || QB.state).paid_revision : undefined});
            if (!r.ok) {
                if (r.state) { apply(r.state); QB.redraw(); }
                // The message comes last: from then on the same button counts as a new press.
                if (r.error === "conflict") { const fresh = await QB.api.act("read").catch(() => ({})); if (fresh.ok) { apply(fresh.state); if (draft) QB.drafts.mark(draft); QB.redraw(); } }
                QB.notice([r.result?.message || QB.errorText(r.error), r.result?.detail || r.detail].filter(Boolean).join(" "), "bad");
                return null;
            }
            if (r.state) { apply(r.state); QB.redraw(); }
            if (done) QB.notice([r.result?.message || done, r.result?.detail].filter(Boolean).join(" "));
            return r;
        } catch {
            QB.notice(unknown || t("결과를 확인하지 못했습니다. 다시 보내지 않고 현재 상태를 다시 읽었습니다.","The outcome is unknown. Nothing was sent again; the current state was read."), "bad");
            try { const fresh = await QB.api.act("read"); if (fresh.ok) { apply(fresh.state); QB.redraw(); } } catch { /* the lost banner covers this */ }
            return null;
        } finally { busy = false; document.body.classList.remove("busy"); }
    };
    const leave = async () => {
        if (!QB.drafts.size) return true;
        const ok = await QB.ask({title:t("저장하지 않은 변경을 버릴까요?","Discard unsaved changes?"), confirm:t("버리기","Discard"), cancel:t("계속 편집","Keep editing"), body:h("p", null, t("입력한 값이 사라집니다.","The values you entered will be lost."))});
        if (ok) QB.drafts.clear();
        return ok;
    };
    QB.go = async (route, force, returning) => {
        if (!force && !await leave()) return;
        QB.drafts.clear();
        const before = QB.route;
        const chosen = route.account || route.key || route.add || route.conversation || route.summary;
        const left = before.page !== route.page && document.documentElement.dataset.ready ? place() : null;
        if (left) places.set(before.page, left);
        if (left || !chosen) origin = returning ? returning.origin : left && chosen ? left : null;
        if (before.add !== route.add || before.account !== route.account) QB.connectReset();
        QB.route = route;
        scrolls.delete("detail"); scrolls.delete("conv");
        const again = returning || (before.page !== route.page && !route.section && places.get(route.page));
        if (before.page !== route.page) { scrolls.clear(); for (const [k, v] of again?.scrolls || []) if (returning || !chosen || k === "list") scrolls.set(k, v); }
        QB.notice("");
        QB.redraw();
        if (before.page !== route.page) {
            if (again) for (const d of document.querySelectorAll("details[data-key]")) if (again.open.includes(d.dataset.key)) d.open = true;
            $("main").scrollTop = again && !chosen ? again.main : 0;
            document.querySelector('.list [aria-current="true"]')?.scrollIntoView({block:"nearest"});
        }
        const title = $("detail-title");
        // A direct request (tray, link) puts focus on what was asked for; moving inside a list keeps it in the list.
        const used = returning?.key && document.querySelector(`[data-key="${CSS.escape(returning.key)}"]`);
        if (used) used.focus({preventScroll:true});
        else if (chosen && title && !document.activeElement?.closest(".list, .crow")) title.focus({preventScroll:true});
        else if (before.page !== route.page) $("main").focus({preventScroll:true});
        if (route.section) $(`s-${route.section}`)?.scrollIntoView();
        else if (matchMedia("(max-width:699px)").matches) scrollTo(0, again && !chosen ? again.window : 0);
    };
    const header = () => {
        const s = QB.state;
        const tasks = s.accounts.filter(QB.needsYou).length;
        return [h("span.brand", null, "quota-baton"), h("nav.menu", {"aria-label":t("메뉴","Menu")}, menu().map(([page, text]) => h("button", {type:"button", "data-key":`menu:${page}`, "aria-current":QB.route.page === page ? "page" : undefined, onclick:() => QB.go({page})}, icon({accounts:"users", conversations:"chat", usage:"chart", activity:"history", settings:"gear"}[page]), h("span", null, text), page === "accounts" && tasks > 0 ? h("span.badge", {title:t(`할 일 ${tasks}개`,`${tasks} need you`)}, h("span.sr", null, t("할 일 ","needs you ")), String(tasks)) : ""))),
            h("div.fresh", null, h("small", null, !s.data_at ? t("연결 안 됨","Not connected") : t(`${fmt.time(new Date(s.data_at))} 기준`,`as of ${fmt.time(new Date(s.data_at))}`)), button(t("새로고침","Refresh"), () => QB.run("read", {}, t("최신 상태입니다.","Up to date.")), {icon:"refresh", only:true, key:"refresh"}))];
    };
    const banner = (s = QB.state) => lost ? h("div.banner.bad", {role:"alert"}, icon("alert"), !s.data_at ? t("코어에 연결할 수 없습니다. 계속 다시 연결하고 있으며, 연결되면 계정이 나타납니다.","The core cannot be reached. Reconnecting; accounts appear once it answers.") : t(`코어에 연결할 수 없습니다. 아래는 ${fmt.when(lost)}의 값입니다. 계속 다시 연결하고 있으며, 그동안은 바꿀 수 없습니다.`,`The core cannot be reached. These are the values from ${fmt.when(lost)}; reconnecting, and nothing can be changed until then.`),
            (s.keys_unreadable || s.keys.some(k => k.enabled)) && button(t("모든 API 키 끄기","Turn off all API keys"), () => QB.run("keys_disable_all", {}, t("모든 API 키를 껐습니다.","All API keys are off.")), {key:"lost:keys", kind:"danger"}), button(t("기록 폴더 열기","Open log folder"), () => QB.run("open_file", {which:"logs"}, ""), {key:"lost:logs"}))
        : s.keys_unreadable ? h("div.banner.bad", {role:"alert"}, icon("alert"), t("API 키 저장소를 읽지 못해 켜진 키가 있는지 알 수 없습니다.","The API key storage cannot be read, so it is unknown whether a key is on."), button(t("모든 API 키 끄기","Turn off all API keys"), () => QB.run("keys_disable_all", {}, t("모든 API 키를 껐습니다.","All API keys are off.")), {key:"unread:keys", kind:"danger"}))
        : QB.codexPace.suspended(s) ? h("div.banner.warn", {role:"alert"}, icon("alert"), t("저장한 Codex 속도 조절이 중지됐습니다.","Saved Codex speed control is stopped."),
            QB.route.section !== "pace" && button(t("계획 확인","Review plan"), QB.codexPace.open, {key:"pace:review"}))
        : QB.state.runtime_mismatch ? h("div.banner.warn", {role:"alert"}, icon("alert"), t("저장된 설정과 실행 중인 값이 다릅니다. 새로고침해 적용됐는지 확인하세요.","Saved settings differ from the running values. Refresh to check whether they applied."))
        : QB.state.move_guard ? h("div.banner.warn", {role:"alert"}, icon("alert"), t(`계정 이동이 잦아 ${fmt.when(QB.state.move_guard.until)}까지 자동 이동을 막았습니다.`,`Accounts changed too often, so automatic switching is off until ${fmt.when(QB.state.move_guard.until)}.`)) : "";
    // While the core is away nothing can be changed, except what stops spending or opens a file.
    QB.lock = root => {
        if (lost) for (const el of root.querySelectorAll(":is(.btn,.toggle,.choices button,input,select)")) if (!el.closest(".toolbar,.used") && !el.matches('[data-key="stop:keys"],[data-key^="file:"],[data-key^="back"],[data-key="cclose"],[data-live]')) el.disabled = true;
    };
    QB.redraw = () => {
        const s = QB.state;
        document.documentElement.lang = QB.lang;
        document.documentElement.dataset.theme = s.theme;
        document.querySelector(".skip").textContent = t("본문으로","Skip to content");
        document.title = `${menu().find(m => m[0] === QB.route.page)[1]} · quota-baton`;
        const active = document.activeElement;
        const key = active?.dataset?.key || (active?.id === "detail-title" ? "#" : null);
        let caret = null;
        try { caret = active.selectionStart; } catch { /* not a text field */ }
        for (const el of document.querySelectorAll("[data-scroll],.list")) scrolls.set(el.dataset.scroll || "list", el.scrollTop);
        // 키는 초안에 두지 않으므로, 화면을 다시 그릴 때 칸에서 칸으로만 옮긴다.
        const secret = $("key-secret")?.value;
        const open = new Set([...document.querySelectorAll("details[open][data-key]")].map(d => d.dataset.key));
        $("top").replaceChildren(...header());
        $("banner").replaceChildren(banner());
        $("main").replaceChildren(QB.pages[QB.route.page](s, QB.route));
        document.body.classList.toggle("lost", !!lost);
        QB.lock($("main"));
        if (secret && $("key-secret")) { $("key-secret").value = secret; $("key-secret").dispatchEvent(new Event("input")); }
        for (const d of document.querySelectorAll("details[data-key]")) if (open.has(d.dataset.key)) d.open = true;
        for (const el of document.querySelectorAll("[data-scroll],.list")) el.scrollTop = scrolls.get(el.dataset.scroll || "list") || 0;
        const back = key === "#" ? $("detail-title") : key && document.querySelector(`[data-key="${CSS.escape(key)}"]`);
        if (back && !$("dialog").open) { back.focus({preventScroll:true}); if (caret !== null && back.setSelectionRange && /text|search|password/.test(back.type)) back.setSelectionRange(caret, caret); }
    };
    // 소식이 와서 다시 그리는 것은 누르는 중이거나 한글을 조합하는 중이면 끝난 뒤로 미룬다.
    // 그사이 단추나 칸이 바뀌면 누른 것이 사라지고 글자가 깨진다.
    let held = false, composing = false, waiting = false;
    const settle = () => setTimeout(() => { if (waiting && !held && !composing) { waiting = false; QB.redraw(); } }, 0);
    QB.refresh = () => { if (held || composing) waiting = true; else QB.redraw(); };
    addEventListener("pointerdown", () => { held = true; }, true);
    for (const end of ["pointerup", "pointercancel", "blur"]) addEventListener(end, e => { if (end !== "blur" || e.target === window) { held = false; settle(); } }, true);
    addEventListener("compositionstart", () => { composing = true; }, true);
    for (const end of ["compositionend", "focusout"]) addEventListener(end, () => { composing = false; settle(); }, true);
    addEventListener("qb:close-request", async () => { if (await leave()) QB.api.act("ui", {close:true}).catch(() => {}); });
    addEventListener("keydown", e => {
        if ((e.ctrlKey || e.metaKey) && e.key === "f" && $("search")) { e.preventDefault(); $("search").focus(); }
        if (e.key === "Escape" && !$("dialog").open && QB.route.conversation) QB.goBack({page:"conversations"});
    });
    const parse = text => { const [page, id] = text.split("/"); return page === "accounts" && id ? (id.startsWith("ck-") ? {page, key:id} : id === "add" ? {page, add:"subscription"} : id === "addkey" ? {page, add:"key"} : {page, account:id}) : page === "conversations" && id ? {page, conversation:id} : page === "settings" && id ? {page, section:id} : {page}; };
    (async () => {
        const first = await QB.api.connect({onState:s => { lost = null; apply(s); QB.refresh(); }, onRoute:r => QB.go(r), onLost:({since}) => { lost = since; QB.refresh(); }});
        apply(first.state);
        const asked = QB.mock?.query.get("route");
        const route = first.route || (asked ? parse(asked) : {page:"accounts"});
        if (["lost", "down"].includes(QB.mock?.query.get("scene"))) lost = first.state.data_at || new Date(QB.now()).toISOString();
        if (route.account && route.add === undefined && QB.mock?.query.get("relogin")) route.add = "relogin";
        QB.redraw();
        await QB.go(route, true);
        document.documentElement.dataset.ready = "1";
    })();
})();
