"use strict";

// A new process could inherit an expired listener's port. Never transmit the
// second half of the launch fragment or any plaintext credential to that port.
function openSession() {
    const parts = location.hash.slice(1).split(".");
    history.replaceState(null, "", location.pathname);
    if (parts.length < 2 || parts.length > 3 ||
        !parts.slice(0,2).every(part => /^[0-9a-f]{64}$/.test(part)) ||
        (parts.length === 3 && !/^(ck-[0-9a-f]{6}|add-key)$/.test(parts[2])) ||
        !crypto.subtle) return null;
    const raw = Uint8Array.from(parts[1].match(/../g), pair => parseInt(pair,16));
    const key = crypto.subtle.importKey("raw", raw, "AES-GCM", false, ["encrypt"]).catch(() => null);
    raw.fill(0);
    return {token:parts[0], key, target:parts[2] || null};
}
let session = openSession();
async function encryptKey(secret) {
    const key = await session.key;
    if (!key) throw new Error("Encryption unavailable");
    const iv = crypto.getRandomValues(new Uint8Array(12));
    const bytes = new TextEncoder().encode(secret);
    try {
        const encrypted = await crypto.subtle.encrypt({name:"AES-GCM",iv,tagLength:128},key,bytes);
        const hex = data => Array.from(data, n => n.toString(16).padStart(2,"0")).join("");
        return hex(iv) + hex(new Uint8Array(encrypted));
    } finally {
        bytes.fill(0);
    }
}
const $ = id => document.getElementById(id);
const content = $("content");
let state;
let page = "accounts";
let editing = null;
let busy = false;
let dirty = false;
let filePending = false;
let refreshRequired = false;
const idleMs = 15 * 60 * 1000;
const maxMs = 2 * 60 * 60 * 1000;
let expires = Date.now() + maxMs;
let lastRequest = Date.now();
let lastTick = performance.now();
let expiryTimer;
function expired() {
    return !session || Date.now() >= expires || performance.now() >= maxMs ||
        Date.now() - lastRequest >= idleMs || performance.now() - lastTick >= idleMs;
}
function endSession() {
    clearTimeout(expiryTimer);
    session = null;
    dirty = false;
    if ($("confirm").open) $("confirm").close();
    if ($("secret")) $("secret").value = "";
    $("details").replaceChildren();
    $("navigation").replaceChildren();
    $("back").hidden = $("refresh").hidden = true;
    $("title").textContent = t("설정", "Settings");
    content.replaceChildren();
    showError(t("설정 연결이 만료되었습니다. 트레이에서 설정을 다시 여세요.",
        "Your settings session expired. Reopen settings from the tray."));
}
function checkSession() {
    clearTimeout(expiryTimer);
    if (expired()) return endSession();
    expiryTimer = setTimeout(checkSession, Math.max(1, Math.min(expires - Date.now(),
        idleMs - (Date.now() - lastRequest), idleMs - (performance.now() - lastTick))));
}
document.addEventListener("visibilitychange", checkSession);
window.addEventListener("pagehide", endSession);
const media = matchMedia("(prefers-color-scheme: dark)");
const t = (ko, en) => state?.language === "en" ? en : ko;
const escape = value => String(value ?? "").replace(/[&<>"']/g, c =>
    ({ "&":"&amp;", "<":"&lt;", ">":"&gt;", '"':"&quot;", "'":"&#39;" })[c]);
const icons = {
    accounts:"M14 20v-2a5 5 0 0 0-5-5H7a5 5 0 0 0-5 5v2 M12 7a4 4 0 1 1-8 0 4 4 0 1 1 8 0 M16 4a3.5 3.5 0 0 1 0 7 M17 14a5 5 0 0 1 5 5v1",
    keys:"M13 14a6 6 0 1 0-3-3l-8 8v3h5v-3h3v-3z M17 7h.1",
    switch:"M3 7h17l-4-4 M21 17H4l4 4",
    reset:"M3 11a9 9 0 1 1 2 7 M3 4v7h7 M12 7v5l3 2",
    notifications:"M4 17h16l-2-3V9a6 6 0 0 0-12 0v5z M10 20q2 3 4 0 M12 2v1",
    display:"M4 3h16q2 0 2 2v10q0 2-2 2H4q-2 0-2-2V5q0-2 2-2z M12 17v4 M8 21h8",
    refresh:"M20 4v6h-6 M4 20v-6h6 M20 10a8.3 8.3 0 0 0-15-3 M4 14a8.3 8.3 0 0 0 15 3",
    add:"M12 5v14 M5 12h14",
    back:"M20 12H4l7-7 M4 12l7 7",
};
const icon = name => `<svg viewBox="0 0 24 24" aria-hidden="true" fill="none" stroke="currentColor"
    stroke-linecap="round" stroke-linejoin="round" stroke-width="1.65"><path d="${icons[name]}"/></svg>`;
function pages() {
    return {
        accounts:t("구독 계정", "Subscriptions"),
        keys:t("예비 API 키", "Reserve API keys"),
        switch:t("계정 전환", "Account switching"),
        reset:t("리셋권", "Reset credits"),
        notifications:t("알림", "Notifications"),
        display:t("화면", "Appearance"),
    };
}
const button = (action, text, index="", style="") =>
    `<button type="button" data-action="${action}" data-index="${index}" class="${style}">${text}</button>`;
const badge = (text, tone="") => `<span class="chip ${tone}">${text}</span>`;
const field = (id, label, input, note="") =>
    `<div class="field"><label for="${id}">${label}</label>${input}${note ? `<small id="${id}-hint">${note}</small>` : ""}</div>`;
const select = (id, items, selected) => `<select id="${id}">${Object.entries(items)
    .map(([key, text]) => `<option value="${key}"${selected === key ? " selected" : ""}>${text}</option>`).join("")}</select>`;
const row = (text, value, note="") =>
    `<div class="row"><div>${text}${note ? `<small>${note}</small>` : ""}</div>${value}</div>`;
const heading = (label, note="", action="") =>
    `<div class="heading"><div><h2>${label}</h2>${note ? `<p>${note}</p>` : ""}</div>${action}</div>`;
const footer = (message, save=t("저장", "Save"), cancel=t("취소", "Cancel")) =>
    `<div class="action-bar"><p>${message}</p><div class="buttons">${button("cancel", cancel)}
    <button type="submit" class="primary" id="save">${save}</button></div></div>`;
function setTheme() {
    const theme = state?.theme || "system";
    document.documentElement.dataset.theme = theme === "system" ? (media.matches ? "dark" : "light") : theme;
}
media.addEventListener("change", setTheme);
function showNotice(message="") {
    $("notice").textContent = message;
    $("error").textContent = "";
}
function showError(message, control) {
    showNotice();
    if (!state) content.replaceChildren();
    $("error").textContent = message;
    if (control) {
        control.setAttribute("aria-invalid", "true");
        control.setAttribute("aria-errormessage", "error");
        const details = control.closest("details");
        if (details) details.open = true;
        control.focus();
    } else {
        $("error").focus();
    }
}
function ask(title, body, confirmText, acknowledge=false) {
    const dialog = $("confirm");
    $("question").textContent = title;
    $("details").innerHTML = body + (acknowledge ? `<label class="acknowledge">
        <input type="checkbox" id="acknowledge">${t("이해했습니다", "I understand")}</label>` : "");
    $("cancel").textContent = t("취소", "Cancel");
    $("accept").textContent = confirmText;
    $("accept").disabled = acknowledge;
    if (acknowledge) $("acknowledge").onchange = () => { $("accept").disabled = !$("acknowledge").checked; };
    dialog.returnValue = "";
    return new Promise(resolve => {
        dialog.onclose = () => resolve(dialog.returnValue === "confirm");
        $("cancel").onclick = () => dialog.close();
        $("accept").onclick = () => {
            if (!acknowledge || $("acknowledge").checked) dialog.close("confirm");
        };
        dialog.showModal();
        $("cancel").focus();
    });
}
async function canLeave() {
    return !dirty || await ask(t("변경한 내용을 버릴까요?", "Discard changes?"),
        `<p>${t("아직 저장하지 않은 입력이 사라집니다.", "You will lose the edits you haven't saved.")}</p>`,
        t("변경 내용 버리기", "Discard changes"));
}
window.addEventListener("beforeunload", event => {
    if (dirty || busy) { event.preventDefault(); event.returnValue = true; }
});
function errorText(code) {
    const messages = {
        conflict:t("다른 곳에서 설정이 바뀌었습니다. 새로고침 후 다시 수정하세요.",
            "These settings changed elsewhere. Refresh before editing again."),
        invalid_caps:t("금액과 만료 시각을 확인하세요.", "Check the amounts and expiration time."),
        invalid_key:t("파일이나 입력란에 Claude API 키 하나만 넣으세요.", "Provide exactly one Claude API key."),
        duplicate:t("이미 등록한 키입니다.", "This key is already registered."),
        quarantined:t("이 조직의 유료 사용이 차단되었습니다.", "Paid use is blocked for this organization."),
        pending:t("유료 요청이 진행 중입니다. 완료 후 다시 시도하세요.", "Wait until the paid request finishes."),
        unauthorized:t("트레이에서 설정을 다시 여세요.", "Reopen settings from the tray."),
        "Settings changed. Refresh and try again.":t("다른 곳에서 설정이 바뀌었습니다. 새로고침 후 다시 수정하세요.",code),
        "API key settings changed. Refresh and try again.":t("다른 곳에서 키 설정이 바뀌었습니다. 새로고침 후 한도를 다시 확인하세요.",code),
        "Invalid encrypted API key":t("암호화된 키를 읽을 수 없습니다. 트레이에서 설정을 다시 여세요.",code),
        "Settings session expired or unauthorized":t("설정 연결이 만료되었습니다. 트레이에서 설정을 다시 여세요.",code),
        "Settings session expired":t("설정 연결이 만료되었습니다. 트레이에서 설정을 다시 여세요.",code),
        "Core rejected the settings request":t("코어에서 설정을 처리하지 못했습니다. 새로고침해 적용 여부를 확인하세요.",code),
        "Core unavailable":t("코어에 연결할 수 없습니다. 트레이에서 실행 상태를 확인하세요.",code),
        "Account not found":t("계정을 찾지 못했습니다. 목록을 새로고침하세요.",code),
        "Invalid Claude API key":t("Claude API 키 한 개를 입력하세요.",code),
        "Invalid API key label":t("키 이름을 확인하세요.",code),
        "API key already registered":t("이미 등록한 키입니다. 새로고침해 목록을 확인하세요.",code),
        "Verified API organization required":t("키 확인을 눌러 조직을 먼저 확인하세요.",code),
        "All spending limits must be positive and expiry must be in the future":t("금액과 만료 시각을 확인하세요.",code),
        "API key or organization quarantined":t("키 또는 조직의 유료 사용이 차단됐습니다.",code),
        "Recovery requires explicit confirmation":t("차단 해제 안내를 읽고 확인해 주세요.",code),
        "Organization is not quarantined":t("이미 차단이 해제된 조직입니다. 새로고침하세요.",code),
        "Cannot recover because the request charge is uncertain":t("과금 여부가 불확실한 요청 때문에 차단을 해제할 수 없습니다.",code),
        "A paid request is pending":t("유료 요청이 끝난 뒤 다시 시도하세요.",code),
        "Disable the API key before changing its stored caps":t("키가 켜져 있습니다. 새로고침한 뒤 한도 변경을 확인하세요.",code),
        "API key verification failed":t("키를 확인하지 못했습니다. 키의 권한과 연결 상태를 확인하세요.",code),
        "API key not found":t("키를 찾지 못했습니다. 목록을 새로고침하세요.",code),
        "API key operation failed":t("키 설정을 처리하지 못했습니다. 새로고침해 현재 상태를 확인하세요.",code),
        "Paid usage requires explicit consent":t("유료 사용을 켜려면 확인이 필요합니다.",code),
        "Key registered but not enabled":t("키가 꺼진 상태로 등록되었습니다. 목록에서 키와 한도를 확인한 뒤 켜세요.",
            "The key was added but left off. Check the key and limits in the list before enabling it."),
        "Spending caps required":t("하루 한도를 입력하세요.",code),
        "Request timed out":t("응답이 늦어지고 있습니다. 새로고침해 현재 상태를 확인하세요.",code),
        "Request too large":t("입력이 너무 깁니다. 키 한 개만 입력하세요.",code),
        "Settings storage unavailable":t("설정 저장소에 연결할 수 없습니다.",code),
    };
    if (Object.hasOwn(messages, code)) return messages[code];
    // Never echo unrecognized server or provider messages into the settings page.
    return t("요청을 처리하지 못했습니다. 새로고침해 현재 상태를 확인하세요.",
        "Could not complete the request. Refresh to check the current state.");
}
function requireRefresh(message) {
    // The operation took effect. Do not expose the original submit button for a retry.
    if ($("secret")) $("secret").value = "";
    dirty = false;
    editing = null;
    refreshRequired = true;
    $("navigation").replaceChildren();
    $("title").textContent = pages()[page];
    $("back").hidden = true;
    content.replaceChildren();
    showError(message);
}
async function send(action, fields={}, success) {
    if (busy || filePending) return;
    if (expired()) return endSession();
    if (refreshRequired && action !== "read") return;
    busy = true;
    const origin = document.activeElement;
    document.querySelector(".shell").inert = true;
    content.setAttribute("aria-busy", "true");
    showNotice(action === "read" ? "" : t("처리 중…", "Working…"));
    try {
        if (action === "add_key") {
            try {
                fields.secret = await encryptKey(fields.secret);
            } catch {
                showError(t("키를 암호화하지 못했습니다. 전송하지 않았습니다.", "Encryption failed. No key was sent."));
                return;
            }
        }
        if (expired()) return endSession();
        const sentAt = Date.now();
        const tick = performance.now();
        const response = await fetch("/api", {
            method:"POST", mode:"same-origin", cache:"no-store", credentials:"omit", redirect:"error",
            headers:{"Content-Type":"application/json", "X-QB-Session":session.token},
            body:JSON.stringify({action, ...fields}),
        });
        const result = await response.json();
        if (!session || response.status === 403) return endSession();
        if (response.ok && result.ok && result.state === null) {
            return requireRefresh(t("저장했습니다. 최신 상태를 불러오지 못했습니다. 새로고침해 확인하세요.",
                "Settings saved, but the latest state is unavailable. Refresh to confirm."));
        }
        if (!response.ok || !result.ok || !result.state) {
            if (action === "add_key" && result.error === "Key registered but not enabled") {
                return requireRefresh(errorText(result.error));
            }
            showError(errorText(result.error || (response.status === 403 ? "unauthorized" : null)));
            return;
        }
        state = result.state;
        refreshRequired = false;
        if (Number.isSafeInteger(state.expires_at)) expires = Math.min(expires,state.expires_at * 1000);
        lastRequest = sentAt;
        lastTick = tick;
        checkSession();
        if (!session) return;
        dirty = false;
        editing = null;
        if (session.target) {
            page = "keys";
            if (session.target === "add-key") editing = {index:-1,enable:false};
            else {
                const index = state.keys.findIndex(key => key.id === session.target);
                if (index >= 0 && !state.keys[index].quarantined) editing = {index,enable:false};
            }
            session.target = null;
        }
        render();
        if (!state.runtime_mismatch) showNotice(success?.() || "");
    } catch {
        showError(t("결과를 확인할 수 없습니다. 다시 저장하기 전에 새로고침하거나 트레이에서 설정을 다시 여세요.",
            "Couldn't confirm the result. Refresh or reopen settings from the tray before saving again."));
    } finally {
        busy = false;
        document.querySelector(".shell").inert = false;
        content.setAttribute("aria-busy", "false");
        if ($("error").textContent) $("error").focus();
        else if (origin?.isConnected && origin !== document.body) origin.focus();
        else $("title").focus();
    }
}
function render() {
    const labels = pages();
    setTheme();
    document.documentElement.lang = state.language;
    document.title = `${labels[page]} · quota-baton`;
    $("navigation").setAttribute("aria-label", t("설정", "Settings"));
    $("navigation").innerHTML = Object.entries(labels).map(([key, title]) =>
        `<button type="button" data-page="${key}"${key === page ? ' aria-current="page"' : ""}>${icon(key)}${title}</button>`).join("");
    $("title").textContent = labels[page];
    $("refresh").hidden = false;
    $("refresh").innerHTML = `${icon("refresh")}${t("새로고침", "Refresh")}`;
    $("back").hidden = true;
    showNotice();
    if (state.runtime_mismatch) {
        showError(t("저장된 설정과 실행 중인 코어의 값이 다릅니다. 새로고침해 적용 여부를 확인하세요.",
            "Saved settings differ from the running core. Refresh to confirm."));
    }
    content.innerHTML = ({accounts:accountsView, keys:keysView, switch:switchView, reset:resetView,
        notifications:notificationsView, display:displayView})[page]();
    if (editing !== null) {
        $("back").hidden = false;
        $("back").innerHTML = `${icon("back")}${t("목록", "List")}`;
    }
}
function navigate(next, target=null) {
    if (expired()) return endSession();
    if (refreshRequired) return;
    page = next;
    editing = target;
    dirty = false;
    render();
    $("title").focus();
}
$("navigation").onclick = async event => {
    const item = event.target.closest("button");
    if (item && await canLeave()) navigate(item.dataset.page);
};
$("back").onclick = async () => { if (await canLeave()) navigate(page); };
$("refresh").onclick = async () => { if (await canLeave()) await send("read"); };
content.addEventListener("input", event => {
    dirty = true;
    event.target.removeAttribute("aria-invalid");
    event.target.removeAttribute("aria-errormessage");
    showNotice();
    if (event.target.id === "activate" || event.target.id === "daily") updateSwitch();
});

// Convert decimal text exactly once. JS floating-point multiplication loses microdollars.
function micros(value) {
    const parts = /^([0-9]+)(?:\.([0-9]{1,6}))?$/.exec(value.trim());
    if (!parts) return null;
    const amount = Number(parts[1] + (parts[2] || "").padEnd(6,"0"));
    return Number.isSafeInteger(amount) && amount > 0 ? amount : null;
}
function decimal(value) {
    if (!Number.isSafeInteger(value) || value < 0) return "";
    const digits = String(value).padStart(7,"0");
    return digits.slice(0,-6) + "." + digits.slice(-6).replace(/(?<=\d{2})0+$/, "");
}
const money = value => decimal(value) ? "$" + decimal(value) : "—";
const localTime = seconds => new Date(seconds*1000).toLocaleString(t("ko-KR","en-US"));
function dateInput(seconds) {
    if (!seconds) return "";
    const date = new Date(seconds*1000);
    if (!Number.isFinite(+date)) return "";
    return new Date(+date - date.getTimezoneOffset()*60000).toISOString().slice(0,19);
}
function capNames() {
    return {
        daily:t("조직 하루 한도", "Daily organization limit"),
        total:t("조직 총액 한도", "Organization total"),
        rolling_5h:t("최근 5시간", "Last 5 hours"),
        rolling_7d:t("최근 7일", "Last 7 days"),
        per_session:t("대화당 한도", "Per conversation"),
        per_request:t("요청당 한도", "Per request"),
    };
}
function capField(name, cap, note="") {
    const required = name === "daily";
    const title = capNames()[name] + (required ? ` <span class="required">${t("(필수)", "(required)")}</span>` : "");
    return field(name, title, `<div class="units usd"><span aria-hidden="true">$</span>
        <input id="${name}" inputmode="decimal" value="${decimal(cap)}" maxlength="28"
         aria-label="${capNames()[name]} (USD)"${note ? ` aria-describedby="${name}-hint"` : ""}
         ${required ? "required" : `placeholder="${t("설정 안 함","No limit")}"`}></div>`, note);
}
function keyTitle(key) {
    if (key.quarantined) return badge(t("사용 차단", "Blocked"),"bad");
    if (key.in_flight) return badge(t("유료 요청 처리 중", "Paid request in progress"),"warn");
    if (!key.enabled) return badge(t("꺼짐", "Off"));
    if (key.caps?.expires_at && key.caps.expires_at <= Date.now()/1000) {
        return badge(t("만료됨", "Expired"),"warn");
    }
    if (key.effective_daily && key.daily_spent >= key.effective_daily) {
        return badge(t("하루 한도 도달", "Daily limit reached"),"warn");
    }
    return badge(t("켜짐", "On"),"on");
}
function keyItem(key, index) {
    const check = key.verified ? t("조직 확인됨","Organization verified") : t("조직 확인 전","Organization unverified");
    const opts = key.caps;
    const actions = [];
    if (key.enabled) actions.push(button("disable_key", t("끄기", "Turn off"), index, "stop"));
    if (!key.enabled && key.verified && !key.quarantined) actions.push(button("activate_key", t("켜기…", "Turn on…"), index));
    if (key.quarantined && key.verified) actions.push(button("recover_key", t("차단 해제…", "Clear block…"), index));
    actions.push(button("edit_key", t("한도 설정", "Edit limits"), index));
    const usage = key.verified ? `<div class="metrics">
        <span>${t("오늘 조직 지출 추정", "Estimated spend today")}<b>${money(key.daily_spent)}</b></span>
        <span>${t("적용 중인 하루 한도", "Effective daily limit")}<b>${money(key.effective_daily ?? opts?.daily)}</b></span>
        <span>${t("적용 중인 총액 한도", "Effective total limit")}<b>${key.effective_total == null ? t("설정 안 함","No limit") : money(key.effective_total)}</b></span>
        </div>` : opts?.daily ? `<div class="metrics"><span>${t("설정한 하루 한도","Daily limit set")}<b>${money(opts.daily)}</b></span></div>` : "";
    const expiry = opts?.expires_at ? ` · ${escape(localTime(opts.expires_at))} ${t("만료", "expiry")}` : "";
    return `<article class="item">
        <div class="heading"><div><div class="identity"><h2>${escape(key.label)}</h2>${keyTitle(key)}</div>
          <p>${check}${expiry}</p></div><div class="buttons">${actions.join("")}</div></div>
        ${usage}
        ${key.quarantined ? `<div class="caution">${t("이 조직의 유료 사용이 차단되었습니다. Anthropic에서 결제와 키 인증 상태를 먼저 확인하세요. 과금 없이 거절된 것으로 확인된 요청만 차단을 해제할 수 있습니다.",
            "Paid use is blocked for this organization. First check billing and API key authentication with Anthropic. Recovery is available only for confirmed zero-charge rejected requests.")}</div>` : ""}
        <div class="account-actions">${button("verify_key",key.verified ? t("키 다시 확인","Verify again") : t("키 확인","Verify key"),index)}
        <small>${t("모델 목록으로 인증을 확인합니다. 잔액은 조회할 수 없습니다.",
              "Checks authentication via the model list. This cannot check the balance.")}</small></div>
    </article>`;
}
function keysView() {
    if (editing !== null) return keyEditor();
    const anyOn = state.keys.some(key => key.enabled);
    return `<div class="heading"><div><h2>Claude</h2>
        <p>${t("구독 계정으로 처리할 수 없을 때만 허용한 키를 사용합니다.",
            "Only allowed keys can be used when no subscription can handle a request.")}</p></div>
        <div class="buttons">${anyOn ? button("disable_keys",t("모두 끄기","Turn all off"),"", "stop") : ""}
        ${button("new_key",icon("add")+t("키 추가","Add key"),"","primary")}</div></div>
        ${state.keys.length ? state.keys.map(keyItem).join("") +
            `<p>${t("지출은 quota-baton이 계산한 추정치입니다. 진행 중인 요청의 예약액을 포함하며 다른 앱의 사용액은 제외합니다.",
                "Spending estimates include pending reservations in quota-baton and exclude other apps.")}</p>`
            : `<div class="item">${t("등록한 API 키가 없습니다. 새 키는 꺼진 상태로 시작합니다.",
                "No API keys registered. New keys are off by default.")}</div>`}`;
}
function keyEditor() {
    const key = state.keys[editing.index];
    const caps = key?.caps || {};
    const active = key?.enabled || (editing.enable && !!caps.daily);
    $("title").textContent = key ? key.label : t("Claude API 키 추가", "Add Claude API key");
    const identity = key ? `<div class="identity">${keyTitle(key)}<p>${
        key.verified ? t("Claude · 조직 확인됨", "Claude · Organization verified")
            : t("Claude · 조직 확인 전", "Claude · Organization unverified")}</p></div>` :
        `<div class="form-grid">
        ${field("label",t("키 이름","Key name"),`<input id="label" required autocomplete="off" autocapitalize="none" spellcheck="false">`)}
        ${field("secret","Claude API "+t("키","key"),
           `<div class="inline"><input id="secret" type="password" autocomplete="new-password" required
             spellcheck="false" aria-describedby="secret-hint" autocapitalize="none">
            ${button("choose_file",t("파일 선택","Choose file"))}
            <input id="keyfile" type="file" hidden></div>`,
           t("키를 붙여넣거나 키 한 개가 든 파일을 선택하세요.", "Paste a key or select a file with one key."))}
        </div>`;
    return `<form id="key-form" novalidate autocomplete="off">
        ${identity}
        ${heading(t("지출 한도", "Spending limits"), t("같은 조직에서는 꺼진 키까지 포함해 가장 낮은 하루·총액 한도를 적용합니다.",
            "Keys in one organization share the lowest daily and total limits, including limits on disabled keys."))}
        ${key?.shared_active ? `<p class="caution">${t("이 조직에 켜진 다른 키가 있습니다. 하루·총액 한도를 바꾸면 다른 키의 사용 가능 금액도 달라질 수 있습니다.",
            "This organization has another active key. Editing the daily or total limit can change how much that key can spend.")}</p>` : ""}
        <div class="form-grid">${capField("daily",caps.daily, t("이 PC의 현지 시각으로 자정에 초기화합니다.",
            "Resets at midnight in this PC’s local time."))}${capField("total", caps.total)}</div>
        <details${["per_session","per_request","rolling_5h","rolling_7d","expires_at"].some(k => caps[k]) ? " open" : ""}>
           <summary>${t("키별 한도와 만료 시각", "Key limits and expiration")}</summary>
           <div class="form-grid">
           ${["rolling_5h","rolling_7d","per_session","per_request"].map(name=>capField(name,caps[name])).join("")}
           ${field("expires_at",t("사용 종료 시각 (현지 시각)", "Stop using at (local time)"),
              `<input type="datetime-local" step="1" id="expires_at" value="${dateInput(caps.expires_at)}">`)}
           </div>
        </details>
        ${key?.enabled ? `<p class="caution">${t("이 키는 켜져 있습니다. 바꾼 한도는 다음 요청부터 적용됩니다.",
             "This key is on. New limits apply from the next request.")}</p>` :
        row(`<h3 id="on-label">${t("지금 켜기","Turn on now")}</h3>`,
           `<label class="toggle"><span id="switch-text">${active ? t("켜짐","On") : t("꺼짐","Off")}</span>
            <input role="switch" id="activate" type="checkbox" aria-labelledby="on-label"
              ${active ? "checked" : ""} ${!caps.daily || (key && (key.quarantined || !key.verified)) ? "disabled" : ""}></label>`,
           key?.quarantined ? t("조직의 유료 사용이 차단됐습니다.", "Paid use is blocked for this organization.") :
              key && !key.verified ? t("목록의 키 확인을 눌러 조직을 먼저 확인하세요.", "Choose Verify key in the list to confirm the organization first.") :
              t("하루 한도를 입력하면 켤 수 있습니다. 구독으로 처리할 수 없는 요청에는 비용이 발생할 수 있습니다.",
              "Enter a daily limit to enable. Requests that subscriptions cannot serve may incur charges."))}
        <p class="info">${t("한도는 예상 비용을 기준으로 합니다. 실제 청구액은 다를 수 있습니다. Claude Console의 지출 한도도 확인하세요.",
           "Limits use estimated costs. Actual charges can differ. Check the spending limit in Claude Console too.")}</p>
        ${footer("",keySubmitText(key,active))}
    </form>`;
}
function keySubmitText(key, active) {
    if (!key) return active ? t("등록하고 켜기…","Add and turn on…") : t("꺼진 상태로 등록","Add with use off");
    if (!active && key.shared_active) return t("공유 한도 변경 확인…","Review shared limits…");
    if (!active) return t("한도 저장","Save limits");
    return key.enabled ? t("한도 변경 확인…","Review limits…") : t("켜기 확인…","Review and turn on…");
}
function updateSwitch() {
    const key = state.keys[editing.index];
    if (!$("activate")) return;
    const mayEnable = micros($("daily").value) !== null && (!key || key.verified && !key.quarantined);
    $("activate").disabled = !mayEnable;
    if (!mayEnable) $("activate").checked = false;
    const active = $("activate").checked;
    $("switch-text").textContent = active ? t("켜짐","On") : t("꺼짐","Off");
    $("save").textContent = keySubmitText(state.keys[editing.index],active);
}
function extractKey(text) {
    if (/sk-ant-(?:admin|oat)/.test(text)) return null;
    const candidates = text.match(/sk-ant-[A-Za-z0-9_-]{20,}/g);
    return candidates?.length === 1 ? candidates[0] : null;
}
content.addEventListener("change", async event => {
    if (event.target.id !== "keyfile") return;
    const file = event.target.files[0];
    if (!file || filePending) return;
    const secret = $("secret");
    secret.value = "";
    event.target.value = "";
    try {
        filePending = true;
        $("save").disabled = true;
        if (file.size > 65536) {
            showError(t("64 KiB 이하의 파일을 선택하세요.", "Select a file up to 64 KiB."),secret);
            return;
        }
        const key = extractKey(await file.text());
        if (!secret.isConnected) return;
        if (!key) return showError(errorText("invalid_key"),secret);
        secret.value = key;
        secret.removeAttribute("aria-invalid");
        dirty = true;
        showNotice(t("파일에서 키 한 개를 읽었습니다.","Read one key from the file."));
    } catch {
        if (secret.isConnected) showError(t("파일을 읽지 못했습니다.", "Could not read the file."),secret);
    } finally {
        filePending = false;
        if (secret.isConnected) $("save").disabled = false;
    }
});
function getCaps() {
    const caps = {};
    for (const name of Object.keys(capNames())) {
        const input = $(name);
        if (!input.value.trim() && name !== "daily") {
            caps[name] = null;
            continue;
        }
        const amount = micros(input.value);
        if (amount === null) {
            showError(`${capNames()[name]}${t("에 0보다 큰 달러 금액을 입력하세요. 소수점 아래 여섯 자리까지 가능합니다.",
                " must be a positive USD amount with up to six decimal places.")}`,input);
            return null;
        }
        caps[name] = amount;
    }
    const expiry = $("expires_at");
    caps.expires_at = expiry.value ? Math.floor(Date.parse(expiry.value)/1000) : null;
    if (!expiry.validity.valid || (expiry.value && !(caps.expires_at > Date.now()/1000))) {
        showError(t("앞으로 사용할 종료 시각을 입력하세요.", "Choose a future expiration time."),expiry);
        return null;
    }
    return caps;
}
async function saveKey() {
    const key = state.keys[editing.index];
    const label = key ? key.label : $("label").value.trim();
    if (!key && (!label || [...label].length > 80 || /sk-ant-/i.test(label))) {
        return showError(t("API 키와 구분할 수 있는 이름을 80자 안으로 입력하세요.",
            "Enter a name up to 80 characters. Do not include the API key."), $("label"));
    }
    const secret = key ? null : extractKey($("secret").value);
    if (!key && !secret) return showError(errorText("invalid_key"),$("secret"));
    const caps = getCaps();
    if (!caps) return;
    const active = key?.enabled || $("activate")?.checked || false;
    const affectsPeerOnly = !active && !!key?.shared_active;
    const needsConsent = active || affectsPeerOnly;
    if (needsConsent) {
        const amounts = Object.entries(capNames()).filter(([k]) => caps[k])
            .map(([k, title])=>`<dt>${title}</dt><dd>${money(caps[k])}</dd>`).join("");
        const expiry = caps.expires_at ? `<dt>${t("사용 종료","Expires")}</dt><dd>${escape(localTime(caps.expires_at))}</dd>` : "";
        const agreed = await ask(affectsPeerOnly ? t("조직 공유 한도를 바꿀까요?", "Change shared limits?")
            : key?.enabled ? t("유료 사용 한도를 바꿀까요?", "Change paid limits?")
            : t("유료 API 사용을 켤까요?", "Allow paid API use?"),
            `<p><strong>${escape(label)}</strong></p><dl>${amounts}${expiry}</dl>
             ${key?.shared_active ? `<p>${t("같은 조직에서 켜진 다른 키의 하루·총액 한도도 바뀔 수 있습니다.",
                "This may change the daily and total limits for other active keys in this organization.")}</p>` : ""}
             <p>${affectsPeerOnly ? t("이 키는 계속 꺼져 있습니다. 다른 키는 변경된 조직 한도에 따라 유료 요청을 보낼 수 있습니다.",
                 "This key will stay off. Other keys may incur charges under the updated organization limits.") :
                 t("구독으로 처리할 수 없을 때만 기존 대화와 새 대화에 유료 API를 사용합니다. 기존 대화는 이전 문맥을 다시 보내는 비용도 듭니다.",
                   "Only when subscriptions cannot serve a request, existing and new conversations can incur API charges. Resending conversation history also costs money.")}</p>
             <p>${t("예를 들어 Opus 5.5에서 입력 20만 토큰을 1시간 캐시에 쓰면 약 $1.60입니다. 출력 비용은 별도입니다.",
             "For example, writing 200,000 input tokens to a one-hour Opus 5.5 cache costs about $1.60, before output.")}</p>
             <p class="caution">${t("예상 비용에 따라 전송을 제한합니다. 실제 청구액은 다를 수 있습니다.",
             "Limits rely on estimates. Actual charges can differ.")}</p>`,
            affectsPeerOnly ? t("꺼진 채 한도 변경","Change limits only") :
            key?.enabled ? t("유료 한도 변경","Change paid limits") : t("유료 사용 켜기","Allow paid use"),true);
        if (!agreed) return;
    }
    const payload = key ? {id:key.id, caps} : {label, secret, enable:active, caps};
    payload.paid_revision = state.paid_revision;
    if (needsConsent) payload.accept_paid = true;
    await send(!key ? "add_key" : active && !key.enabled ? "enable_key" : "key_caps", payload, () =>
        !key ? t("키를 등록했습니다.", "Key added.") : t("키 설정을 저장했습니다.", "Key settings saved."));
}

const accountName = account => escape(account.label || account.id);
const providerName = account => account.provider?.toLowerCase() === "codex" ? "Codex" : "Claude";
const noAccounts = () => `<p>${t("등록된 계정이 없습니다. 트레이에서 계정 추가를 선택하세요.",
    "No subscriptions yet. Choose Add account in the tray.")}</p>`;
function accountItem(account,index) {
    const credits = providerName(account) === "Codex";
    const status = !account.enabled ? badge(t("사용 안 함","Disabled")) :
        account.paused ? badge(t("일시 중지","Paused")) :
        account.drain ? badge(t("새 대화 받지 않음","No new conversations")) : "";
    const creditStatus = credits && account.allow_credits ? badge(t("유료 크레딧 허용","Paid credits allowed"),"warn") : "";
    const reserve = `${t("남길 사용량","Keep available")} · ${t("5시간","5 hours")} ${escape(account.reserve_5h)}% · ${t("주간","Weekly")} ${escape(account.reserve_7d)}%`;
    return `<article class="item"><div class="heading">
        <div><div class="identity"><h3>${accountName(account)}</h3>${status}${creditStatus}</div>
        <p>${reserve}</p></div>${button("edit_account",t("계정 설정","Manage"),index)}</div></article>`;
}
function accountsView() {
    if (editing !== null) return accountEditor(state.accounts[editing.index]);
    if (!state.accounts.length) return noAccounts();
    return ["Claude","Codex"].map(provider => {
        const items = state.accounts.map((a,i)=>providerName(a) === provider ? accountItem(a,i) : "").join("");
        return items ? `<section>${heading(provider)}${items}</section>` : "";
    }).join("");
}
function integerInput(id, value, min, max, suffix="") {
    const input = `<input id="${id}" type="text" inputmode="numeric" value="${escape(value)}" maxlength="${String(max).length}"
        data-min="${min}" data-max="${max}">`;
    return suffix ? `<div class="units">${input}<span>${suffix}</span></div>` : input;
}
function integer(id) {
    const input = $(id);
    const raw = input.value.trim();
    const {min,max} = input.dataset;
    if (!/^\d+$/.test(raw) || +raw < +min || +raw > +max) {
        showError(t(`${min}에서 ${max} 사이의 정수를 입력하세요.`,`Enter a whole number from ${min} to ${max}.`),input);
        return null;
    }
    return Number(raw);
}
function accountEditor(account) {
    $("title").textContent = account.label || account.id;
    const isCodex = providerName(account) === "Codex";
    const operation = (name,text) => button(`account_${name}`,text,editing.index);
    return `<form id="account-form" novalidate>
        ${heading(t("다른 작업에 남겨 둘 사용량","Reserve quota for other work"),
            t("남은 비율이 설정값 이하면 기존 대화의 다음 요청도 이 계정으로 보내지 않습니다. 0%는 제한을 끕니다.",
              "At or below either reserve, even the next request in an existing conversation skips this account. Set 0% to remove that reserve."))}
        <div class="form-grid">
            ${field("reserve_5h",t("5시간 한도에서 남길 비율","Keep from 5-hour quota"),integerInput("reserve_5h",account.reserve_5h,0,100,"%"))}
            ${field("reserve_7d",t("주간 한도에서 남길 비율","Keep from weekly quota"),integerInput("reserve_7d",account.reserve_7d,0,100,"%"))}
        </div>
        <p>${t("이미 보낸 요청이나 다른 앱의 사용으로 실제 잔여량은 더 줄어들 수 있습니다.",
            "Requests already in progress and use in other apps can reduce the actual amount left.")}</p>
        ${footer(t("저장하면 다음 요청부터 적용됩니다.", "Applies to the next request after saving."))}
        </form>
        ${heading(t("계정 사용", "Account access"),providerName(account))}
        ${row(t("계정 사용 상태","Account status"),
            account.paused ? operation("enable",t("다시 시작","Resume")) + operation("disable",t("끄기","Turn off")) :
            account.enabled ? operation("disable",t("끄기","Turn off")) : operation("enable",t("켜기","Turn on")),
            account.paused ? t("일시 중지","Paused") : account.enabled ? t("켜짐","On") : t("꺼짐","Off"))}
        ${row(t("새 대화 받기","New conversations"),
            account.drain ? operation("undrain",t("다시 받기","Accept again")) : operation("drain",t("받지 않기","Stop accepting")),
            account.drain ? t("새 대화를 받지 않습니다.", "Not accepting new conversations.") :
                t("중지해도 기존 대화는 유지됩니다.", "Stopping preserves existing conversations."))}
        ${isCodex ? row(t("유료 크레딧 사용", "Paid credits"),
            account.allow_credits ? operation("credits_off",t("허용 끄기","Turn off")) : operation("credits_on",t("사용 허용…","Allow use…")),
            account.allow_credits ? t("구독 한도에 도달하면 크레딧을 쓸 수 있습니다.","Allowed when the subscription reaches its limit.") :
                t("현재 허용하지 않습니다.", "Currently off.")) : ""}`;
}
function weeklyPlacementFields() {
    if (state.gate_weekly_pct == null || state.gate_weekly_pct_max == null) return "";
    const max = escape(state.gate_weekly_pct_max);
    const running = state.runtime?.gate_weekly_pct;
    return `${heading(t("주간 한도와 새 대화 배정", "Weekly quota and new conversations"),
        t("예상 주간 사용률이 기준 이상이면 새 대화를 다른 계정에 먼저 배정합니다. 배정할 수 있는 다른 계정이 없으면 이 계정에도 배정합니다.",
          "When projected weekly usage reaches or exceeds this threshold, new conversations go to other accounts first. If no other account can take a conversation, this account can still take it."))}
        <div class="form-grid">${field("weekly-placement", t("주간 한도에서 사용한 비율", "Weekly quota used"),
            `<div class="units"><input id="weekly-placement" type="number" inputmode="decimal" step="any" min="0" max="${max}"
                value="${escape(state.gate_weekly_pct)}" aria-describedby="weekly-placement-hint"><span>%</span></div>`,
            t(`리셋 직전에 쓰는 기준(${max}%)까지 입력할 수 있습니다.`,
              `The near-reset threshold (${max}%) is the highest value you can enter.`) +
                (running != null && running !== state.gate_weekly_pct
                    ? ` · ${t("현재 적용값", "Running value")} ${escape(running)}%` : ""))}</div>`;
}
function switchView() {
    const data = editing === null ? null : state.accounts[editing.index];
    if (data) {
        $("title").textContent = data.label || data.id;
        return `<form id="spread-form" novalidate>${heading(t("대화 분산 기준","Conversation spreading"),
            t("비워 두면 전체 기준을 따릅니다.","Leave blank to use the global threshold."))}
            <div class="form-grid">${field("threshold",t("동시에 사용 중인 대화 수","Active conversations"),
             integerInput("threshold",data.spread_threshold ?? "",1,Number.MAX_SAFE_INTEGER),
             `${t("전체 기준","Global threshold")} · ${escape(state.spread_threshold)}`)}</div>
             ${footer(t("다음 계정 배정부터 적용됩니다.","Applies from the next placement."))}</form>`;
    }
    return `${heading(t("대화 분산 기준", "Conversation spreading"),
        t("활성 대화 수가 기준에 닿으면 새 대화를 다른 계정에 먼저 배정합니다. 대화 수를 제한하지는 않습니다.",
            "At the threshold, new conversations go to other accounts first. This is not a hard limit."))}
        <form id="default-spread-form" novalidate>
        <div class="form-grid">${field("default-threshold",t("전체 기준","Global threshold"),
            integerInput("default-threshold",state.spread_threshold,1,Number.MAX_SAFE_INTEGER),
            state.runtime_mismatch && state.runtime?.spread_threshold != null ?
                `${t("현재 적용값","Running value")} · ${escape(state.runtime.spread_threshold)}` : "")}</div>
        ${weeklyPlacementFields()}
        ${footer(t("다음 계정 배정부터 적용됩니다.", "Applies from the next placement."),
             t("전체 기준 저장","Save global thresholds"))}</form>
        ${state.accounts.length ? heading(t("계정별 기준","Account thresholds")) : noAccounts()}
        ${state.accounts.map((a,i)=>row(`<h3>${accountName(a)}</h3>`,
            button("edit_spread",t("기준 변경","Edit threshold"),i),
            `${providerName(a)} · ${a.spread_threshold == null ? t("전체 기준 사용","Use global threshold") : escape(a.spread_threshold)}` +
            (a.effective_spread_threshold != null && a.effective_spread_threshold !== (a.spread_threshold ?? state.spread_threshold)
                ? ` · ${t("현재 적용값","Running value")} ${escape(a.effective_spread_threshold)}` : ""))).join("")}`;
}
function notificationsView() {
    return `<form id="notifications-form" novalidate>
        ${heading(t("새 대화 급증","New conversation surge"),
           t("한 클라이언트가 10분 동안 만든 새 대화 수가 설정값을 넘으면 알립니다.",
             "Warn when a single client creates more than this many conversations in 10 minutes."))}
        <div class="form-grid">${field("burst",t("10분당 새 대화 수","New conversations per 10 minutes"),
            integerInput("burst",state.burst_new_sessions,0,4294967295),
            state.runtime_mismatch && state.runtime?.burst_new_sessions != null ?
                `${t("현재 적용값","Running value")} · ${escape(state.runtime.burst_new_sessions)}` : "")}</div>
        ${footer("")}</form>`;
}
function resetView() {
    return `${heading(t("만료 직전 자동 사용","Automatic use before expiry"))}
        ${row(t("계정별 리셋권 관리","Reset credits by account"),
          button("reset_settings",t("자동 사용 설정 열기","Open automatic use settings")),
          t("Windows 트레이 창에서 만료일과 사용 기록을 확인하고 자동 사용을 켜거나 모두 중지할 수 있습니다.",
              "Use the tray window to check expiry and history, enable automatic use or stop it for all accounts."))}
        <p>${t("리셋권은 유료 크레딧과 별개입니다. 설정을 열어도 리셋권은 소모되지 않습니다.",
           "Reset credits are separate from paid credits. Opening settings does not use a reset credit.")}</p>`;
}
function displayView() {
    return `<form id="display-form">
        ${row(`<label for="language">${t("표시 언어","Language")}</label>`,
          select("language",{ko:"한국어",en:"English"},state.language))}
        ${row(`<label for="theme">${t("테마","Theme")}</label>`,
          select("theme",{light:t("밝게","Light"),dark:t("어둡게","Dark"),system:t("Windows 설정 따르기","Follow Windows")},state.theme))}
        ${footer(t("저장하면 열린 화면에 반영됩니다.","Applies to open windows when you save."))}
        </form>`;
}
content.addEventListener("click", async event => {
    const target = event.target.closest("[data-action]");
    if (!target || busy || filePending) return;
    const {action} = target.dataset;
    const index = Number(target.dataset.index);
    if (action === "choose_file") {
        $("keyfile").click();
        return;
    }
    if (action === "reset_settings") {
        await send(action, {}, () => t("트레이에서 리셋권 설정을 확인하세요.", "Check reset credit settings in the tray."));
        return;
    }
    if (!await canLeave()) return;
    if (action === "cancel") return navigate(page);
    if (action === "new_key") return navigate("keys",{index:-1,enable:false});
    if (action === "edit_key" || action === "activate_key") {
        return navigate("keys",{index,enable:action === "activate_key"});
    }
    if (action === "edit_account" || action === "edit_spread") return navigate(page,{index});
    if (action === "disable_keys") {
        await send(action,{},()=>t("모든 API 키를 껐습니다.", "All API keys are off."));
    } else if (action === "recover_key") {
        const key = state.keys[index];
        if (!await ask(t("조직 사용 차단 해제", "Clear organization block"),
            `<p><strong>${escape(key.label)}</strong></p>
             <p>${t("Anthropic에서 결제 상태와 API 키 인증 상태를 먼저 확인해야 합니다. 계속하면 온라인에서 키와 조직을 다시 확인합니다.",
                "First confirm billing and API key authentication with Anthropic. Continuing verifies the key and organization online.")}</p>
             <p>${t("과금 없이 거절된 것으로 확인된 요청에 한해 차단을 해제합니다. 과금 여부가 불확실한 요청은 해제할 수 없습니다.",
                "Only confirmed zero-charge rejected requests are eligible for recovery. A request with uncertain charges cannot be cleared.")}</p>
             <p>${t("해제되면 같은 조직의 모든 API 키가 꺼집니다. 다시 사용하려면 키를 별도로 켜야 합니다.",
                "After recovery, every API key in this organization is turned off. Turn keys on separately to use them again.")}</p>`,
             t("확인 후 차단 해제","Verify and clear block"), true)) return;
        await send(action,{id:key.id,paid_revision:state.paid_revision,acknowledge:true},() =>
            t("차단을 해제했습니다. 같은 조직의 모든 키를 껐습니다.", "Block cleared. All keys in this organization are off."));
    } else if (action === "disable_key" || action === "verify_key") {
        const key = state.keys[index];
        await send(action,{id:key.id},()=>action === "disable_key" ?
           t(`${key.label} 키를 껐습니다.`, `Turned off ${key.label}.`) :
           state.keys.find(k=>k.id === key.id)?.verified ? t("키와 조직을 확인했습니다.","Key and organization verified.") :
             t("조직을 확인하지 못했습니다.","Organization not verified."));
    } else if (action.startsWith("account_")) {
        const account = state.accounts[index];
        const operation = action.slice("account_".length);
        if (operation === "credits_on" && !await ask(t("유료 크레딧 사용","Use paid credits"),
            `<p><strong>${accountName(account)}</strong></p>
             <p>${t("이 계정의 구독 한도에 도달한 뒤 잔액이 있으면 유료 크레딧을 사용하도록 허용할까요?",
             "Allow this account to use paid credits when the subscription reaches its limit and credits are available?")}</p>
             <p>${t("현재 잔액","Current balance")} · ${escape(account.credit_balance ?? t("확인 불가","Unavailable"))}</p>`,
            t("크레딧 사용","Use credits"))) return;
        const payload = {id:account.id,operation,revision:state.revision};
        if (operation === "credits_on") payload.accept_paid = true;
        await send("account",payload,()=>t("계정 설정을 변경했습니다.","Account settings updated."));
    }
});
content.addEventListener("submit", async event => {
    event.preventDefault();
    if (busy || filePending) return;
    const revision = state.revision;
    const saved = ()=>t("설정을 저장했습니다.", "Settings saved.");
    switch (event.target.id) {
        case "key-form": return saveKey();
        case "account-form": {
            const reserve_5h = integer("reserve_5h");
            if (reserve_5h === null) return;
            const reserve_7d = integer("reserve_7d");
            if (reserve_7d === null) return;
            return send("reserve",{id:state.accounts[editing.index].id, reserve_5h, reserve_7d, revision},saved);
        }
        case "default-spread-form": {
            const fields = {revision};
            const spread_threshold = integer("default-threshold");
            if (spread_threshold === null) return;
            if (spread_threshold !== state.spread_threshold || (state.runtime?.spread_threshold != null &&
                spread_threshold !== state.runtime.spread_threshold)) fields.spread_threshold = spread_threshold;
            const weekly = $("weekly-placement");
            if (weekly) {
                const pct = weekly.valueAsNumber;
                const max = state.gate_weekly_pct_max;
                if (!Number.isFinite(pct) || pct < 0 || pct > max) {
                    showError(t(`0에서 ${max} 사이의 비율을 입력하세요.`, `Enter a percentage from 0 to ${max}.`), weekly);
                    return;
                }
                if (pct !== state.gate_weekly_pct || (state.runtime?.gate_weekly_pct != null &&
                    pct !== state.runtime.gate_weekly_pct)) fields.gate_weekly_pct = pct;
            }
            return send("default_spread", fields, saved);
        }
        case "spread-form": {
            const isDefault = !$("threshold").value.trim();
            const spread_threshold = isDefault ? null : integer("threshold");
            if (!isDefault && spread_threshold === null) return;
            return send("spread",{id:state.accounts[editing.index].id, spread_threshold, revision},saved);
        }
        case "notifications-form": {
            const burst_new_sessions = integer("burst");
            if (burst_new_sessions === null) return;
            return send("notifications",{burst_new_sessions,revision},saved);
        }
        case "display-form":
            return send("display",{language:$("language").value, theme:$("theme").value, revision},saved);
    }
});
setTheme();
send("read");
