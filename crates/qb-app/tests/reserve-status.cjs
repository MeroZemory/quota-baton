"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
let en = false;
const t = (ko, english) => en ? english : ko;
global.QB = {
    t, state:{data_at:"2026-12-27T09:00:00Z"},
    words:{
        window:w => w === "5h" ? t("5시간", "5-hour") : t("주간", "Weekly"),
        state:s => [s]
    }
};
require("../ui/accounts.js");

const rule = (flexible, fresh, assigned, cause = "crossed") =>
    ({flexible, new_allowed:fresh, assigned_allowed:assigned, cause});
const open = rule(true, true, true);
const assigned = rule(true, false, true);
const fixed = rule(false, false, false);
const window5 = {reserve_field:"5h", reserve_pct:20, remaining_pct:20};
const account = (short, weekly = null, overrides = {}) => ({
    state:"ready", pool_eligible:true, windows:[window5], reserve_5h:20, reserve_7d:weekly ? 10 : 0,
    active_conversations:11,
    reserve_status:{short, weekly, inflight:0,
        new_allowed:[short,weekly].every(x => !x || x.new_allowed),
        assigned_allowed:[short,weekly].every(x => !x || x.assigned_allowed)},
    ...overrides
});
const view = (...args) => QB.reserveView(account(...args), true);

test("고정, 유연, 기존 배정만, 유연 차단을 구분한다", () => {
    assert.equal(view(fixed).line, "고정 · 다음 요청 차단");
    assert.equal(view(open).line, "유연 · 새 대화도 허용");
    assert.equal(view(assigned, null, {state:"reserve", pool_eligible:false}).line, "유연 · 기존 대화만 허용");
    assert.equal(view(rule(true, false, false)).line, "유연 · 다음 요청 차단");
    assert.equal(view(rule(true, false, false, "full")).line, "고정 · 다음 요청 차단");
});

test("한 창이 열려도 실제 차단한 창을 표시한다", () => {
    assert.equal(view(open, fixed).headline, "주간 고정 · 다음 요청 차단");
    assert.equal(QB.reserveEffect(account(assigned, fixed), window5, false, true)[0], "이 기준은 기존 대화만 통과");
    assert.equal(view(assigned, fixed).headline, "주간 고정 · 다음 요청 차단");
    assert.equal(view(fixed, open).headline, "5시간 고정 · 다음 요청 차단");
    assert.equal(QB.reserveEffect(account(open, fixed), window5, false, true)[0], "이 기준 통과");
});

test("반올림된 같은 값으로 판정을 유추하지 않는다", () => {
    const before = rule(true, true, true, null);
    assert.equal(view(before), null);
    assert.equal(QB.reserveEffect(account(before), window5, false, true)[0], "");
    assert.equal(QB.reserveEffect(account(fixed), window5, false, true)[0], "다음 요청 차단");
    assert.equal(QB.reserveEffect(account(fixed), window5, true, true)[0], "저장 전 · 현재 20% 고정 · 다음 요청 차단");
});

test("관측 부족과 오래된 관측은 허용으로 보이지 않는다", () => {
    for (const cause of ["expired", "missing", "future-cause"]) {
        const unknown = rule(true, true, true, cause);
        assert.match(view(unknown).headline, /확인 필요/);
        assert.doesNotMatch(view(unknown).help, /허용/);
        assert.match(QB.reserveEffect(account(unknown), window5, false, true)[0], /확인 필요/);
    }
});

test("일시정지, 한도, 인증, 새 배정 끄기, 크레딧 보호가 우선한다", () => {
    for (const state of ["quota", "paused", "disabled", "relogin", "credits"])
        assert.equal(view(open, null, {state}).line, state);
    assert.equal(view(open, null, {drain:true}).line, "새 배정 꺼짐");
    assert.equal(view(open, null, {pool_eligible:false}).line, "새 배정 제외");
    assert.equal(view(open, null, {credits:{protected:true}}).line, "유료 크레딧 보호");
});

test("이미 처리 중인 요청은 과거 활성 대화 수와 다르고 차단 후에도 남는다", () => {
    const a = account(fixed);
    assert.equal(QB.reserveView(a,true).count, "처리 중인 요청 0건");
    a.reserve_status.inflight = 3;
    const v = QB.reserveView(a,true);
    assert.equal(v.count, "처리 중인 요청 3건");
    assert.match(v.headline, /차단/);
    assert.doesNotMatch(v.help, /11/);
});

test("구버전, 오프라인, 누락된 관측에 현재 허용이나 처리 수가 남지 않는다", () => {
    for (const [a,live] of [[account(open),false], [account(open,null,{reserve_status:null}),true],
        [account(open,null,{reserve_status:undefined}),true]]) {
        assert.doesNotMatch(QB.reserveView(a,live).help, /허용|처리 중/);
        assert.match(QB.reserveEffect(a,window5,false,live)[0], /확인 필요/);
    }
});

test("한국어와 영어가 동일한 판정을 전달한다", () => {
    en = true;
    try {
        assert.equal(view(assigned).line, "Flexible · Assigned only");
        assert.equal(view(open, fixed).headline, "Weekly Fixed · Next requests blocked");
        assert.equal(view(open).count, "0 requests in progress");
    } finally { en = false; }
});

test("연결 끊김 배너로 전환한 첫 프레임부터 이전 허용과 요청 수를 숨긴다", () => {
    const a = account(open);
    global.document = {querySelector:selector => selector.includes("lost:logs")};
    try {
        assert.doesNotMatch(QB.reserveView(a).help, /허용|처리 중/);
        assert.match(QB.reserveEffect(a, window5, false)[0], /확인 필요/);
        global.document.querySelector = () => null;
        assert.match(QB.reserveView(a).line, /새 대화도 허용/);
    } finally { delete global.document; }
});

test("오래된 창이 있어도 다른 창의 확정 차단과 배정 거부를 무시하지 않는다", () => {
    assert.equal(view(rule(true, false, false, "expired"), fixed).headline, "주간 고정 · 다음 요청 차단");
    assert.doesNotMatch(view(open, null, {drain:true}).headline, /새 대화.*허용/);
    assert.doesNotMatch(view(open, null, {pool_eligible:null}).line, /허용/);
});
