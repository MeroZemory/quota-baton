"use strict";
// Sign in, sign in again, and hand a take-over to the tray's own wizard.
(() => {
    const {t, h, icon, button, fmt} = QB;
    const W = QB.words;
    let flow = null;    // the sign-in this screen started
    let target = null;  // the account it was started for, when signing in again
    let timer = 0;
    let unseen = false; // the last question about the sign-in got no answer
    const stop = () => { clearTimeout(timer); timer = 0; };
    // Leaving the screen does not cancel a sign-in that is still open in the browser.
    QB.connectReset = () => { if (flow?.status !== "pending") { stop(); flow = null; target = null; } };
    const showing = () => QB.route.add === (target ? "relogin" : "subscription") && (!target || QB.route.account === target);
    const poll = () => {
        stop();
        timer = setTimeout(async () => {
            if (flow?.status !== "pending") return;
            try {
                const r = await QB.api.act("login_status", {id:flow.id});
                if (unseen === r.ok) { unseen = !r.ok; if (flow) QB.refresh(); }
                if (r.ok && r.login && flow && r.login.status !== flow.status) {
                    flow = r.login; QB.refresh();
                    if (showing()) document.getElementById("detail-title")?.focus({preventScroll:true});
                    else { QB.notice(flow.status === "completed" ? t("로그인을 마쳤습니다.", "You are signed in.") : t("로그인을 마치지 못했습니다.", "Sign-in did not finish."), flow.status === "completed" ? "ok" : "bad"); flow = null; target = null; }
                }
            } catch { if (!unseen) { unseen = true; QB.refresh(); } /* asked again below; the sign-in itself goes on in the browser */ }
            if (flow?.status === "pending") poll();
        }, 1000);
    };
    const start = async (provider, method, account) => {
        const r = await QB.run("login_start", {provider, method}, "");
        if (r) { flow = r.login; unseen = false; target = account || null; poll(); QB.redraw(); }
    };
    const back = () => { stop(); flow = null; QB.redraw(); };
    const ended = login => {
        const other = login.status === "completed" && target && login.account && login.account !== target;
        const text = {completed:other ? t("다른 계정으로 로그인되었습니다.", "You signed in with another account.") : t("로그인을 마쳤습니다.", "You are signed in."),
            expired:t("시간이 지나 로그인이 취소되었습니다.", "The sign-in timed out."), cancelled:t("로그인을 취소했습니다.", "Sign-in cancelled.")}[login.status] || t("로그인하지 못했습니다.", "Sign-in did not finish.");
        const more = other ? [t("지금 로그인한 계정은 ", "It was saved to "), QB.accountLink(login.account), t(" 계정에 저장했습니다. 원래 고치려던 계정은 그대로입니다.", ". The account you meant to fix has not changed.")]
            : login.status === "completed" ? t("새 요청부터 이 계정을 쓸 수 있습니다.", "It can be used from the next request.")
            : [t("바뀐 것은 없습니다.", "Nothing was changed."), login.status === "failed" && login.method === "device" && t(" ChatGPT의 보안 설정이나 워크스페이스 관리자에게 코드 로그인이 허용되어 있는지 확인하세요.", " Check that sign-in with a code is allowed in ChatGPT’s security settings or by your workspace admin.")];
        return h("section.sec", {role:"status"}, h("p", null, h("b", null, text)), h("p.muted", null, more), h("div.inline.gap", null,
            login.status === "completed" && login.account && button(t("계정으로 가기","Go to the account"), () => { const id = login.account; flow = null; QB.go({page:"accounts", account:id}, true); }, {kind:"primary", key:"flow:done"}),
            (login.status !== "completed" || other) && button(login.method === "device" ? t("새 코드 받기","Get a new code") : t("다시 시도","Try again"), () => start(login.provider, login.method, target), {key:"flow:again", kind:other ? "" : "primary"}),
            login.status !== "completed" && button(t("돌아가기","Back"), back, {key:"flow:back"})));
    };
    const waiting = login => {
        if (login.status !== "pending") return ended(login);
        const cancel = async () => { const r = await QB.run("login_cancel", {id:login.id}, t("로그인을 취소했습니다.", "Sign-in cancelled.")); if (r) back(); };
        if (!showing()) return h("section.sec", null, h("p", null, h("b", null, t(`진행 중인 ${W.provider(login.provider)} 로그인이 있습니다.`, `A ${W.provider(login.provider)} sign-in is already open.`))), h("p.muted", null, t("그 로그인을 마치거나 취소하면 새로 시작할 수 있습니다.", "Finish or cancel it before starting another.")),
            h("div.inline.gap", null, button(t("진행 중인 로그인 보기","Show it"), () => QB.go(target ? {page:"accounts", account:target, add:"relogin"} : {page:"accounts", add:"subscription"}), {kind:"primary", key:"flow:show"}), button(t("로그인 취소","Cancel sign-in"), cancel, {key:"flow:cancel"})));
        const copy = (value, text) => async () => { const ok = await QB.copy(value); QB.notice(ok ? text : t("복사하지 못했습니다.", "Could not copy."), ok ? "ok" : "bad"); };
        return h("section.sec", null, h("ol.steps", null,
            h("li", null, h("b", null, t("브라우저에서 로그인 페이지를 여세요", "Open the sign-in page in your browser")), h("p.mono.url", null, login.url), h("div.inline", null,
                button(login.code ? t("코드 복사하고 열기","Copy code and open") : t("브라우저로 열기","Open in browser"), async () => {
                    const copied = login.code && await QB.copy(login.code);
                    QB.run("login_open", {id:login.id}, copied ? t("코드를 복사했습니다. 브라우저에 붙여넣으세요.", "Code copied. Paste it in the browser.") : t("브라우저에서 로그인을 이어 가세요.", "Continue in the browser."));
                }, {icon:"external", kind:"primary", key:"flow:open"}),
                button(t("주소 복사","Copy address"), copy(login.url, t("주소를 복사했습니다.", "Address copied.")), {icon:"copy", key:"flow:copy"}))),
            login.code && h("li", null, h("b", null, t("그 페이지에 이 코드를 넣으세요", "Enter this code on that page")), h("div.inline", null, h("span.code", null, login.code), button(t("코드 복사","Copy code"), copy(login.code, t("코드를 복사했습니다.", "Code copied.")), {icon:"copy", key:"flow:code"}),
                button(t("다른 사람에게 보낼 안내문 복사","Copy instructions to send"), copy(t(`1. 이 주소를 여세요: ${login.url}\n2. 연결할 계정으로 로그인하세요.\n3. 이 코드를 입력하세요: ${login.code}`, `1. Open ${login.url}\n2. Sign in with the account to connect.\n3. Enter this code: ${login.code}`), t("안내문을 복사했습니다.", "Instructions copied.")), {key:"flow:guide"}))),
            h("li", null, h("b", null, t("로그인을 마치면 이 화면이 저절로 바뀝니다", "This screen changes by itself when you finish")), h("p.muted", null, t(`${fmt.when(login.expires_at)}까지 기다립니다.`, `It waits until ${fmt.when(login.expires_at)}.`)), unseen && h("p.badtext", {role:"status"}, t("코어와 연결이 끊겨 같은 로그인을 다시 확인하고 있습니다. 새로 시작하지 않아도 됩니다.", "The core cannot be reached. The same sign-in is being checked again; there is no need to start over.")))),
            h("div.inline.gap", null, button(t("로그인 취소","Cancel sign-in"), cancel, {key:"flow:cancel"})));
    };
    const method = (provider, account) => QB.row(W.provider(provider), h("div.inline", null, button(t("브라우저로 로그인","Sign in with a browser"), () => start(provider, "browser", account), {icon:"login", kind:provider === QB.route.provider ? "primary" : "", key:`m:${provider}`}),
            provider === "codex" && button(t("코드로 로그인","Sign in with a code"), () => start("codex", "device", account), {key:"m:device"})),
        provider === "codex" ? t("코드 방식은 다른 PC나 휴대폰에서 로그인할 때 씁니다.", "Use a code to sign in on another PC or a phone.") : null);
    QB.connectPanel = (route, a) => {
        if (route.add === "key") return QB.newKeyPanel();
        if (route.add === "relogin" && a) return [h("header.dhead", null, h("div.dtitle", null, h("span.prov", null, W.provider(a.provider)), h("h1", {tabindex:"-1", id:"detail-title"}, QB.name(a.name), t(" 다시 로그인"," · sign in again"))), h("p", null, a.name.email ? t(`${a.name.email} 계정으로 로그인하세요. 다른 계정으로 로그인하면 이 계정은 바뀌지 않습니다.`, `Sign in as ${a.name.email}. Another account will not change this one.`) : t("이 계정으로 로그인하세요. 다른 계정으로 로그인하면 이 계정은 바뀌지 않습니다.", "Sign in with this account. Another account will not change this one."))),
            flow ? waiting(flow) : h("section.sec", null, method(a.provider, a.id))];
        return [h("header.dhead", null, h("h1", {tabindex:"-1", id:"detail-title"}, t("계정 추가","Add an account")), h("p.muted", null, t("이미 있는 계정으로 로그인하면 그 계정의 로그인만 새로 고칩니다.", "Signing in with an account you already have only renews its sign-in."))),
            flow ? waiting(flow) : [QB.section([icon("login"), t("새로 로그인", "Sign in")], ...(QB.route.provider === "codex" ? ["codex", "claude"] : ["claude", "codex"]).map(p => method(p))),
                QB.section([icon("external"), t("이 PC의 다른 앱에서 가져오기", "Import from another app on this PC")],
                    QB.row("Claude Code · Codex", button(t("트레이에서 가져오기…","Import in the tray…"), () => QB.run("open_tray", {which:"takeover"}, t("트레이에서 폴더를 고르세요.", "Choose the folder in the tray.")), {key:"take"}),
                        t("앱의 로그인 폴더를 고르고, 찾은 계정과 주의할 점을 확인한 뒤 가져옵니다. Codex는 앱을 끈 뒤에 됩니다. 원래 앱에서는 다시 로그인해야 할 수 있습니다.", "Choose the app’s sign-in folder, check the account and the warning, then import. Close Codex first. The original app may need a new sign-in."))),
                QB.section([icon("key"), t("API 키", "API key")], QB.row("Claude", button(t("API 키 추가","Add an API key"), () => QB.go({page:"accounts", add:"key"}), {icon:"key", key:"add:key"}), t("구독으로 처리할 수 없을 때만 쓰고, 쓴 만큼 요금이 나옵니다.", "Used only when no subscription can serve a request, and billed per use."), {show:true}))]];
    };
})();
