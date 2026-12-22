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
let page = "home";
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
        home:t("일반 설정", "Settings"),
        accounts:t("다른 작업에 남길 양", "Reserve for other work"),
        switch:t("대화 분산 기준", "Conversation spreading"),
        login:t("계정 연결", "Connect accounts"),
        keys:t("비용 관리", "Costs"),
        reset:t("리셋권", "Reset credits"),
        stop:t("긴급 제어와 종료", "Emergency stop and quit"),
    };
}
/* Setting-row icons are from Lucide (https://lucide.dev), used under this license:

ISC License

Copyright (c) for portions of Lucide are held by Cole Bemis 2013-2022 as part of Feather (MIT). All other copyright (c) for Lucide are held by Lucide Contributors 2022.

Permission to use, copy, modify, and/or distribute this software for any
purpose with or without fee is hereby granted, provided that the above
copyright notice and this permission notice appear in all copies.

THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
*/
const lucide = {
    "sun":"<circle cx=\"12\" cy=\"12\" r=\"4\" /> <path d=\"M12 2v2\" /> <path d=\"M12 20v2\" /> <path d=\"m4.93 4.93 1.41 1.41\" /> <path d=\"m17.66 17.66 1.41 1.41\" /> <path d=\"M2 12h2\" /> <path d=\"M20 12h2\" /> <path d=\"m6.34 17.66-1.41 1.41\" /> <path d=\"m19.07 4.93-1.41 1.41\" />",
    "moon":"<path d=\"M12 3a6 6 0 0 0 9 9 9 9 0 1 1-9-9Z\" />",
    "monitor":"<rect width=\"20\" height=\"14\" x=\"2\" y=\"3\" rx=\"2\" /> <line x1=\"8\" x2=\"16\" y1=\"21\" y2=\"21\" /> <line x1=\"12\" x2=\"12\" y1=\"17\" y2=\"21\" />",
    "rows-2":"<rect width=\"18\" height=\"18\" x=\"3\" y=\"3\" rx=\"2\" /> <path d=\"M3 12h18\" />",
    "columns-2":"<rect width=\"18\" height=\"18\" x=\"3\" y=\"3\" rx=\"2\" /> <path d=\"M12 3v18\" />",
    "minus":"<path d=\"M5 12h14\" />",
    "panel-top":"<rect width=\"18\" height=\"18\" x=\"3\" y=\"3\" rx=\"2\" /> <path d=\"M3 9h18\" />",
    "languages":"<path d=\"m5 8 6 6\" /> <path d=\"m4 14 6-6 2-3\" /> <path d=\"M2 5h12\" /> <path d=\"M7 2h1\" /> <path d=\"m22 22-5-10-5 10\" /> <path d=\"M14 18h6\" />",
    "shield":"<path d=\"M20 13c0 5-3.5 7.5-7.66 8.95a1 1 0 0 1-.67-.01C7.5 20.5 4 18 4 13V6a1 1 0 0 1 1-1c2 0 4.5-1.2 6.24-2.72a1.17 1.17 0 0 1 1.52 0C14.51 3.81 17 5 19 5a1 1 0 0 1 1 1z\" />",
    "shield-check":"<path d=\"M20 13c0 5-3.5 7.5-7.66 8.95a1 1 0 0 1-.67-.01C7.5 20.5 4 18 4 13V6a1 1 0 0 1 1-1c2 0 4.5-1.2 6.24-2.72a1.17 1.17 0 0 1 1.52 0C14.51 3.81 17 5 19 5a1 1 0 0 1 1 1z\" /> <path d=\"m9 12 2 2 4-4\" />",
    "arrow-left-right":"<path d=\"M8 3 4 7l4 4\" /> <path d=\"M4 7h16\" /> <path d=\"m16 21 4-4-4-4\" /> <path d=\"M20 17H4\" />",
    "bell":"<path d=\"M6 8a6 6 0 0 1 12 0c0 7 3 9 3 9H3s3-2 3-9\" /> <path d=\"M10.3 21a1.94 1.94 0 0 0 3.4 0\" />",
    "bell-off":"<path d=\"M8.7 3A6 6 0 0 1 18 8a21.3 21.3 0 0 0 .6 5\" /> <path d=\"M17 17H3s3-2 3-9a4.67 4.67 0 0 1 .3-1.7\" /> <path d=\"M10.3 21a1.94 1.94 0 0 0 3.4 0\" /> <path d=\"m2 2 20 20\" />",
    "log-in":"<path d=\"M15 3h4a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2h-4\" /> <polyline points=\"10 17 15 12 10 7\" /> <line x1=\"15\" x2=\"3\" y1=\"12\" y2=\"12\" />",
    "coins":"<circle cx=\"8\" cy=\"8\" r=\"6\" /> <path d=\"M18.09 10.37A6 6 0 1 1 10.34 18\" /> <path d=\"M7 6h1v4\" /> <path d=\"m16.71 13.88.7.71-2.82 2.82\" />",
    "ticket":"<path d=\"M2 9a3 3 0 0 1 0 6v2a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2v-2a3 3 0 0 1 0-6V7a2 2 0 0 0-2-2H4a2 2 0 0 0-2 2Z\" /> <path d=\"M13 5v2\" /> <path d=\"M13 17v2\" /> <path d=\"M13 11v2\" />",
    "octagon-alert":"<path d=\"M12 16h.01\" /> <path d=\"M12 8v4\" /> <path d=\"M15.312 2a2 2 0 0 1 1.414.586l4.688 4.688A2 2 0 0 1 22 8.688v6.624a2 2 0 0 1-.586 1.414l-4.688 4.688a2 2 0 0 1-1.414.586H8.688a2 2 0 0 1-1.414-.586l-4.688-4.688A2 2 0 0 1 2 15.312V8.688a2 2 0 0 1 .586-1.414l4.688-4.688A2 2 0 0 1 8.688 2z\" />",
    "file-text":"<path d=\"M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z\" /> <path d=\"M14 2v4a2 2 0 0 0 2 2h4\" /> <path d=\"M10 9H8\" /> <path d=\"M16 13H8\" /> <path d=\"M16 17H8\" />",
    "folder-open":"<path d=\"m6 14 1.5-2.9A2 2 0 0 1 9.24 10H20a2 2 0 0 1 1.94 2.5l-1.54 6a2 2 0 0 1-1.95 1.5H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h3.9a2 2 0 0 1 1.69.9l.81 1.2a2 2 0 0 0 1.67.9H18a2 2 0 0 1 2 2v2\" />",
    "info":"<circle cx=\"12\" cy=\"12\" r=\"10\" /> <path d=\"M12 16v-4\" /> <path d=\"M12 8h.01\" />",
    "chevron-down":"<path d=\"m6 9 6 6 6-6\" />",
    "chevron-right":"<path d=\"m9 18 6-6-6-6\" />",
    "external-link":"<path d=\"M15 3h6v6\" /> <path d=\"M10 14 21 3\" /> <path d=\"M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6\" />",
    "user-plus":"<path d=\"M16 21v-2a4 4 0 0 0-4-4H6a4 4 0 0 0-4 4v2\" /> <circle cx=\"9\" cy=\"7\" r=\"4\" /> <line x1=\"19\" x2=\"19\" y1=\"8\" y2=\"14\" /> <line x1=\"22\" x2=\"16\" y1=\"11\" y2=\"11\" />",
    "key-round":"<path d=\"M2.586 17.414A2 2 0 0 0 2 18.828V21a1 1 0 0 0 1 1h3a1 1 0 0 0 1-1v-1a1 1 0 0 1 1-1h1a1 1 0 0 0 1-1v-1a1 1 0 0 1 1-1h.172a2 2 0 0 0 1.414-.586l.814-.814a6.5 6.5 0 1 0-4-4z\" /> <circle cx=\"16.5\" cy=\"7.5\" r=\".5\" fill=\"currentColor\" />",
    "power":"<path d=\"M12 2v10\" /> <path d=\"M18.4 6.6a9 9 0 1 1-12.77.04\" />",
};
const glyph = (name, cls="i") => `<svg class="${cls}" viewBox="0 0 24 24" aria-hidden="true" focusable="false" fill="none"
    stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">${lucide[name]}</svg>`;
// The settings list: one row per setting, top to bottom.
// A row either opens its choices in place (chevron down) or goes to a page (chevron right).
let openRow = "";
let lastAccountId = null;
let homeReturn = null;
const nbsp = text => String(text).replace(/ (?=\d)/g, "\u00a0");
function choices(row, list, current, label) {
    return `<div class="choices" role="group" aria-label="${label}">${list.map(([value, text, icon]) =>
        `<button type="button" id="choice-${row}-${value}" data-choice="${row}:${value}" aria-pressed="${value === current}"
            aria-label="${label} ${text}" title="${text}">${icon ? glyph(icon) : ""}<span class="lbl">${text}</span></button>`).join("")}</div>`;
}
function homeItems() {
    const last = state.accounts.find(account => account.id === lastAccountId);
    const floors = account => account.reserve_5h || account.reserve_7d
        ? nbsp(`${t("5시간","5h")} ${account.reserve_5h}% · ${t("주간","Weekly")} ${account.reserve_7d}%`)
        : t("설정 안 함", "Not set");
    const withFloors = state.accounts.filter(account => account.reserve_5h || account.reserve_7d).length;
    const keysOn = state.keys.filter(key => key.enabled).length;
    const creditsOn = state.accounts.filter(account => account.allow_credits).length;
    const themeName = {light:t("밝게","Light"), dark:t("어둡게","Dark"), system:t("시스템","System")};
    const layoutName = {stacked:t("위아래","Stacked"), side:t("좌우","Side by side")};
    const textName = {inline:t("한 줄","One line"), above:t("게이지 위","Above gauge")};
    return {
        theme:{icon:{light:"sun", dark:"moon", system:"monitor"}[state.theme] || "monitor", name:t("테마","Theme"),
            sub:t("이 창과 트레이에 바로 적용","Applies to this window and the tray"), value:themeName[state.theme],
            control:() => choices("theme", [["light",themeName.light,"sun"],["dark",themeName.dark,"moon"],
                ["system",themeName.system,"monitor"]], state.theme, t("테마","Theme"))},
        arrange:{icon:state.limit_layout === "side" ? "columns-2" : "rows-2", name:t("트레이 한도 배치","Tray limit layout"),
            sub:t("5시간과 주간을 놓는 방향","How the 5-hour and weekly limits are placed"), value:layoutName[state.limit_layout],
            control:() => choices("arrange", [["side",layoutName.side,"columns-2"],["stacked",layoutName.stacked,"rows-2"]],
                state.limit_layout, t("한도 배치","Limit layout"))},
        density:{icon:state.limit_text === "above" ? "panel-top" : "minus", name:t("시간·잔량 표시","Time and remaining"),
            sub:t("잔량과 초기화 시각의 자리","Where remaining and reset time go"), value:textName[state.limit_text],
            control:() => choices("density", [["above",textName.above,"panel-top"],["inline",textName.inline,"minus"]],
                state.limit_text, t("시간과 잔량 위치","Time and remaining position"))},
        lang:{icon:"languages", name:t("언어","Language"), sub:t("저장하면 열린 화면에 바로 적용","Applies to open windows when saved"),
            cond:true, value:state.language === "en" ? "English" : "한국어",
            control:() => choices("lang", [["ko","한국어"],["en","English"]], state.language, t("언어","Language"))},
        keep:{icon:withFloors ? "shield-check" : "shield", name:t("다른 작업에 남길 양","Reserve for other work"),
            sub:last ? t("방금 본 계정 · 다음 요청부터","Account you just viewed · from the next request")
                : t("계정별로 설정 · 다음 요청부터","Set per account · from the next request"), cond:true,
            value:last ? `${accountName(last)} ${escape(last.id)} · ${floors(last)}`
                : !state.accounts.length ? t("등록된 계정 없음","No subscriptions")
                : nbsp(t(`계정 ${state.accounts.length}개 중 ${withFloors}개 설정`,`${withFloors} of ${state.accounts.length} accounts set`)),
            go:last ? `account:${last.id}` : "accounts",
            goLabel:last ? t(`${last.id} 남길 양 조정`,`Adjust reserve for ${last.id}`) : t("계정별 남길 양 보기","View reserves by account")},
        spread:{icon:"arrow-left-right", name:t("대화 분산 기준","Conversation spreading"),
            sub:t("다음 배정부터 · 대화 수 상한 아님","From the next placement · not a conversation cap"), cond:true,
            value:state.gate_weekly_pct != null ? nbsp(t(`주간 ${state.gate_weekly_pct}%부터 양보`,`Yield from ${state.gate_weekly_pct}% weekly`))
                : nbsp(t(`대화 ${state.spread_threshold}개부터 분산`,`Spread from ${state.spread_threshold} conversations`)),
            go:"switch", goLabel:t("분산 기준 변경","Change spreading")},
        burst:{icon:state.burst_new_sessions ? "bell" : "bell-off", name:t("새 대화 급증 알림","New conversation surge"),
            sub:t("한 클라이언트 기준","Per client"),
            value:state.burst_new_sessions ? nbsp(t(`10분에 ${state.burst_new_sessions}개부터`,`From ${state.burst_new_sessions} in 10 minutes`))
                : t("알림 끔","Off"),
            go:"switch:burst", goLabel:t("알림 기준 변경","Change alert threshold")},
        login:{icon:"log-in", name:t("계정 연결","Connect accounts"), risk:1,
            sub:t("로그인을 시작하기 전에는 브라우저가 열리지 않음","No browser opens until you start a sign-in"),
            value:t("Claude·Codex 로그인 · 권한 이관","Claude·Codex sign-in · takeover"), go:"login", goLabel:t("계정 연결 열기","Open account connection")},
        cost:{icon:"coins", name:t("비용 관리","Costs"), risk:1, sub:t("API 요금과 크레딧은 따로 계산","API charges and credits are counted separately"),
            value:nbsp(t(`API 키 ${keysOn}개 켜짐 · 크레딧 허용 ${creditsOn}개`,`${keysOn} API keys on · credits on ${creditsOn} accounts`)),
            go:"keys", goLabel:t("비용 관리 열기","Open costs")},
        reset:{icon:"ticket", name:t("리셋권","Reset credits"), risk:1, sub:t("조회만으로는 소모되지 않음","Viewing never uses a credit"),
            value:t("트레이 창에서 보유와 자동 사용 관리","Holdings and automatic use in the tray window"), go:"reset", goLabel:t("리셋권 열기","Open reset credits")},
        stop:{icon:"octagon-alert", name:t("긴급 제어와 종료","Emergency stop and quit"), risk:2,
            sub:t("이미 보낸 요청은 취소되지 않음","Requests already sent are not cancelled"),
            value:keysOn ? nbsp(t(`API 키 ${keysOn}개 사용 중 · 종료는 확인 후`,`${keysOn} API keys in use · quit asks first`))
                : t("차단 안 함 · 종료는 확인 후","Nothing blocked · quit asks first"),
            go:"stop", goLabel:t("긴급 제어와 종료 열기","Open emergency stop and quit")},
        files:{icon:"file-text", name:t("설정 파일","Settings file"), sub:"config.toml", value:t("메모장으로 열기","Open in Notepad"),
            request:"open_config", goLabel:t("설정 파일 열기","Open settings file")},
        logs:{icon:"folder-open", name:t("로그 폴더","Log folder"), sub:t("코어와 트레이 기록","Core and tray logs"),
            value:t("탐색기로 열기","Open in Explorer"), request:"open_logs", goLabel:t("로그 폴더 열기","Open log folder")},
        version:{icon:"info", name:t("버전","Version"), value:escape(state.version || t("확인 불가","Unavailable")), info:true},
    };
}
function trayPreview() {
    const inline = state.limit_text !== "above";
    const line = (label, remaining, width, reset) => `<div class="limit"><span class="lab">${label}</span>
        <strong>${t(`${remaining}% 남음`,`${remaining}% left`)}</strong><span class="track"><i class="w${width}"></i></span>
        <time>${reset}</time></div>`;
    return `<div class="preview" role="img" aria-label="${t("트레이 미리보기","Tray preview")}: ${t("5시간 77% 남음, 18:00 초기화; 주간 45% 남음, 금 09:00 초기화",
        "5-hour 77% left, resets 18:00; weekly 45% left, resets Fri 09:00")}">
        <small>${t("트레이 미리보기 · 예시 값","Tray preview · sample values")}</small>
        <div class="limits ${inline ? "inline" : "above"}">${line(t("5시간","5-hour"),77,77,"18:00")}${line(t("주간","Weekly"),45,45,t("금 09:00","Fri 09:00"))}</div>
        ${state.limit_layout === "side" ? `<small class="fit" role="status">${t("표시 공간이 좁아 위아래로 표시합니다. 넓어지면 좌우로 돌아옵니다.",
            "There is not enough room, so limits are stacked. They return side by side where wider.")}</small>` : ""}</div>`;
}
function homeRow(key, item) {
    const pair = ["arrange", "density"];
    const open = item.control && (openRow === key || (pair.includes(key) && pair.includes(openRow)));
    let tail;
    if (item.control) {
        tail = open ? `<div class="ctl">${item.control()}</div><button type="button" class="go" data-open="${key}" aria-expanded="true"
                aria-label="${item.name} ${t("닫기","close")}" title="${t("닫기","Close")}">${glyph("chevron-down","i turn")}</button>`
            : `<div class="val">${item.value}</div><button type="button" class="go" data-open="${key}" aria-expanded="false"
                aria-label="${item.name} ${t("바꾸기","change")} · ${t("현재","current")} ${item.value}" title="${t("이 자리에서 바꾸기","Change here")}">${glyph("chevron-down")}</button>`;
    } else if (item.info) {
        tail = `<div class="val">${item.value}</div><span></span>`;
    } else {
        const target = item.go ? `data-go="${item.go}"` : `data-request="${item.request}"`;
        tail = `<div class="val">${item.value}</div><button type="button" class="go" ${target} aria-label="${item.goLabel}"
            title="${item.goLabel}">${glyph(item.request ? "external-link" : "chevron-right")}</button>`;
    }
    const classes = ["srow", item.risk ? `risk${item.risk}` : "", item.cond ? "cond" : "", open ? "open" : "",
        item.control && !open ? "openable" : "", String(item.value).length > 14 && !open ? "longv" : ""].filter(Boolean).join(" ");
    return `<div class="${classes}" data-row="${key}"${item.control && !open ? ` data-open-row="${key}"` : ""}>
        <span class="state">${glyph(item.icon)}</span><div class="nm"><b>${item.name}</b>${
        item.sub && (open || item.risk || item.cond) ? `<small class="sub">${item.sub}</small>` : ""}</div>${tail}</div>${
        open && key === "density" ? trayPreview() : ""}`;
}
function homeView() {
    const items = homeItems();
    const list = keys => keys.map(key => homeRow(key, items[key])).join("");
    return `<p class="lead">${t("현재 값을 한 줄씩 · 줄을 누르면 그 자리에서 바뀝니다","Current values, one per line · select a line to change it here")}</p>
        <div class="slist">${list(["theme","arrange","density","lang","keep","spread","burst"])}
        <h2 class="divide">${glyph("coins")}<span>${t("돈, 인증, 진행 중인 작업에 영향","Affects money, sign-in or running work")}</span></h2>
        ${list(["login","cost","reset","stop"])}
        <h2 class="divide">${glyph("file-text")}<span>${t("파일과 버전","Files and version")}</span></h2>
        ${list(["files","logs","version"])}</div>`;
}
function loginView() {
    return `${heading(t("계정 연결","Connect accounts"),
        t("구독 계정 추가와 다시 로그인은 트레이에서 진행합니다. Claude는 주소를 복사하거나 브라우저를 열어 로그인합니다. Codex는 브라우저 로그인을 고르면 브라우저가 열립니다.",
          "Adding a subscription and signing in again happen in the tray. For Claude, copy the address or open the browser yourself. For Codex, choosing browser sign-in opens the browser."))}
        ${row(t("구독 계정 추가","Add a subscription"), button("add_account", `${glyph("user-plus")}${t("트레이에서 계정 추가 열기","Open Add account in the tray")}`),
            t("Claude 또는 Codex를 고른 뒤 로그인합니다. 기존 로그인을 새 요청으로 덮지 않습니다.",
              "Choose Claude or Codex, then sign in. An existing sign-in is not replaced by a new request."))}
        ${row(t("갱신 권한 이관","Take over refresh rights"), button("open_takeover", `${glyph("key-round")}${t("트레이에서 이관 열기","Open takeover in the tray")}`),
            t("이미 로그인한 Claude Code나 Codex의 갱신 권한을 넘겨받습니다. 원래 앱에서 다시 로그인해야 할 수 있습니다.",
              "Takes over refresh rights from a signed-in Claude Code or Codex. You may need to sign in again in that app."))}`;
}
function stopView() {
    const keysOn = state.keys.filter(key => key.enabled).length;
    return `${heading(t("긴급 제어","Emergency stop"),
        t("이미 보낸 요청은 취소되지 않습니다. 아래 동작은 다음 요청부터 적용됩니다.",
          "Requests already sent are not cancelled. These actions apply from the next request."))}
        ${row(t("API 키 사용 모두 중지","Stop all API key use"), button("disable_keys", t("모든 API 키 끄기","Turn off all API keys"), "", "stop"),
            keysOn ? t(`지금 켜진 키 ${keysOn}개`,`${keysOn} keys on now`) : t("켜진 키가 없습니다.","No keys are on."))}
        ${row(t("리셋권 자동 사용 모두 중지","Stop all automatic reset-credit use"), button("reset_settings", t("트레이에서 리셋권 창 열기","Open reset credits in the tray")),
            t("트레이 창의 '모두 중지'는 계정별 설정보다 우선합니다.","Stop all in the tray window overrides each account's setting."))}
        ${heading(t("종료","Quit"))}
        <p>${t("이 창을 닫아도 코어는 계속 요청을 처리합니다. 코어까지 끄려면 트레이의 종료 메뉴에서 확인한 뒤 종료하세요.",
            "Closing this window keeps the core serving requests. To stop the core too, use Quit in the tray and confirm.")}</p>`;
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
const footer = (message, save=t("저장", "Save"), cancel=t("취소", "Cancel"), id="save") =>
    `<div class="action-bar"><p>${message}</p><div class="buttons">${button("cancel", cancel)}
    <button type="submit" class="primary" id="${id}">${save}</button></div></div>`;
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
    const scroll = {x:window.scrollX, y:window.scrollY};
    const originId = origin?.id;
    const originAction = origin?.dataset?.action;
    const originIndex = origin?.dataset?.index;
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
        else if (origin?.isConnected && origin !== document.body) origin.focus({preventScroll:true});
        else {
            // The list redraws after every save: stay on the control that was used.
            const replacement = (originId && $(originId)) || (originAction &&
                content.querySelector(`[data-action="${originAction}"][data-index="${originIndex}"]`));
            if (replacement) {
                replacement.focus({preventScroll:true});
                window.scrollTo(scroll.x, scroll.y);
            } else if (page !== "home") $("title").focus();
        }
    }
}
function render() {
    const labels = pages();
    setTheme();
    document.documentElement.lang = state.language;
    document.title = `${labels[page]} · quota-baton`;
    $("title").textContent = labels[page];
    $("refresh").hidden = false;
    $("refresh").innerHTML = `${icon("refresh")}${t("새로고침", "Refresh")}`;
    $("back").hidden = page === "home";
    $("back").innerHTML = `${icon("back")}${t("설정 목록", "All settings")}`;
    document.body.dataset.page = page;
    showNotice();
    if (state.runtime_mismatch) {
        showError(t("저장된 설정과 실행 중인 코어의 값이 다릅니다. 새로고침해 적용 여부를 확인하세요.",
            "Saved settings differ from the running core. Refresh to confirm."));
    }
    content.innerHTML = ({home:homeView, accounts:accountsView, keys:keysView, reset:resetView, login:loginView, stop:stopView,
        switch:() => switchView() + (editing === null ? notificationsView() : "")})[page]();
    if (editing !== null) {
        $("back").hidden = false;
        $("back").innerHTML = `${icon("back")}${t("목록", "List")}`;
    }
}
function navigate(next, target=null) {
    if (expired()) return endSession();
    if (refreshRequired) return;
    if (page === "home" && next !== "home") homeReturn = document.activeElement?.closest("[data-row]")?.dataset.row || homeReturn;
    page = next;
    editing = target;
    dirty = false;
    if (page === "accounts" && editing !== null) lastAccountId = state.accounts[editing.index]?.id ?? lastAccountId;
    render();
    if (page === "home") {
        const back = homeReturn && content.querySelector(`[data-row="${homeReturn}"] .go`);
        (back || $("title")).focus();
        if (!back) window.scrollTo(0,0);
        return;
    }
    $("title").focus();
}
$("back").onclick = async () => {
    if (!await canLeave()) return;
    if (editing !== null) navigate(page);
    else navigate("home");
};
// Settings-list interactions: open a row in place, pick a value, go to a page, or ask the tray.
content.addEventListener("click", async event => {
    if (page !== "home" || busy || filePending) return;
    const choice = event.target.closest("[data-choice]");
    if (choice) {
        const [row, value] = choice.dataset.choice.split(":");
        if (choice.getAttribute("aria-pressed") === "true") return;
        const revision = state.revision;
        const done = () => t("설정을 저장했습니다.", "Settings saved.");
        if (row === "theme" || row === "lang") {
            return send("display", {revision, theme:row === "theme" ? value : state.theme,
                language:row === "lang" ? value : state.language}, done);
        }
        return send("tray_limits", {revision, limit_layout:row === "arrange" ? value : state.limit_layout,
            limit_text:row === "density" ? value : state.limit_text}, done);
    }
    const toggle = event.target.closest("[data-open]") || (!event.target.closest("button") && event.target.closest("[data-open-row]"));
    if (toggle) {
        const key = toggle.dataset.open || toggle.dataset.openRow;
        const pair = ["arrange", "density"];
        openRow = openRow === key || (pair.includes(key) && pair.includes(openRow)) ? "" : key;
        render();
        content.querySelector(`[data-row="${key}"] .go`)?.focus();
        return;
    }
    const go = event.target.closest("[data-go]");
    if (go) {
        homeReturn = go.closest("[data-row]").dataset.row;
        const [target, detail] = go.dataset.go.split(":");
        if (target === "account") {
            const index = state.accounts.findIndex(account => account.id === detail);
            return navigate("accounts", index >= 0 ? {index} : null);
        }
        navigate(target);
        if (detail === "burst") $("burst")?.focus();
        return;
    }
    const request = event.target.closest("[data-request]");
    if (request) {
        const opened = request.dataset.request === "open_config"
            ? t("트레이에 설정 파일 열기를 요청했습니다.", "Asked the tray to open the settings file.")
            : t("트레이에 로그 폴더 열기를 요청했습니다.", "Asked the tray to open the log folder.");
        return send(request.dataset.request, {}, () => opened);
    }
});
content.addEventListener("keydown", event => {
    if (page === "home" && event.key === "Escape" && openRow) {
        const key = openRow;
        openRow = "";
        render();
        content.querySelector(`[data-row="${key}"] .go`)?.focus();
    }
});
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
        ${footer("", undefined, undefined, "save-burst")}</form>`;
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
    if (action === "add_account" || action === "open_takeover") {
        await send(action, {}, () => action === "add_account"
            ? t("트레이에서 계정 추가 메뉴를 확인하세요.", "Check Add account in the tray.")
            : t("트레이에서 갱신 권한 이관을 확인하세요.", "Check takeover in the tray."));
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
    }
});
setTheme();
send("read");
