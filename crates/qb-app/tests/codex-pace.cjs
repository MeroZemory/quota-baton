"use strict";
// node --test crates/qb-app/tests/codex-pace.cjs
const test = require("node:test");
const assert = require("node:assert/strict");
globalThis.window = globalThis;
const now = Date.parse("2026-12-28T03:30:00Z");
globalThis.QB = {now:() => now};
require("../ui/text.js");
require("../ui/codex-pace.js");
const pace = QB.codexPace;
const first = {id:"cx-01aaab"}, second = {id:"cx-01aabb"}, accounts = [first,second];
const off = {mode:"off", until:0, slow_fast:false, accounts:[]};
const balance = {mode:"balance", until:now/1000 + 3607, slow_fast:false, accounts:[first.id]};
const boost = {...balance, mode:"boost"};

test("밸런스를 고르면 감속을 허용하되 저장한 유지 선택은 읽어 온다", () => {
    const draft = {...pace.form(off), mode:"balance", accounts:[first.id]};
    assert.ok(pace.issues(draft, accounts));
    draft.date = pace.form(balance).date;
    assert.equal(pace.issues(draft, accounts), "");
    assert.equal(pace.request(draft).slow_fast, true);
    assert.equal(pace.request(draft).until, now/1000 + 3600);
    assert.deepEqual(pace.request(pace.form(balance)), balance, "시각을 편집하지 않으면 초 단위도 보존한다");
    assert.deepEqual(pace.request({...pace.form(balance), slow_fast:true, mode:"boost"}), boost);
    assert.deepEqual(pace.request({...draft, mode:"off"}), off);
});

test("지난 시한과 대상 계정은 다음 설정으로 이어지지 않는다", () => {
    const expired = {...boost, until:now/1000};
    assert.equal(pace.active(expired, now - 1), expired);
    assert.equal(pace.active(expired), null);
    assert.deepEqual(pace.request(pace.form(expired)), off);
    assert.equal(pace.form(expired).date, "");
    assert.deepEqual(pace.form(expired).accounts, []);
    assert.ok(pace.issues({...pace.form(boost), date:"2020-01-01T00:01"}, accounts));
    assert.ok(pace.issues({...pace.form(boost), accounts:[]}, accounts));
    assert.ok(pace.issues(pace.form(boost), [second]));
    assert.equal(pace.issues(pace.form(off), []), "");
});

test("적용 범위와 저장 확인은 현재 실행 중인 설정과 대조한다", () => {
    QB.state = {settings:{codex_pace:balance}, runtime:{codex_pace:boost}};
    assert.equal(pace.policy(first), boost);
    assert.equal(pace.policy(second), null);
    assert.equal(pace.same(balance, boost), false);
    assert.equal(pace.same(balance, {...balance, slow_fast:true}), false);
    assert.equal(pace.same(balance, {...balance, accounts:[first.id,second.id]}), false);
    assert.equal(pace.same({...boost, accounts:[first.id,second.id]}, {...boost, accounts:[second.id,first.id]}), true);
    assert.equal(pace.same(off, undefined), false);
    QB.state.runtime = null;
    assert.equal(pace.policy(first), null);
});

test("재시작 후 저장된 계획과 회차 변경으로 멈춘 계정은 다시 적용할 때까지 CLI를 따른다", () => {
    QB.state = {settings:{codex_pace:balance}, runtime:{codex_pace:off}};
    assert.ok(pace.suspended(QB.state));
    assert.equal(pace.policy(first), null);
    assert.deepEqual(pace.request(pace.form(QB.state.settings.codex_pace)), balance);
    QB.state.runtime.codex_pace = balance;
    assert.equal(pace.suspended(QB.state), false);
    assert.equal(pace.policy({...first, pace_status:"stopped"}), null);
    assert.equal(pace.policy({...first, pace_status:"waiting"}), balance);
    QB.state.settings.codex_pace = {...balance, until:now/1000};
    QB.state.runtime.codex_pace = off;
    assert.equal(pace.suspended(QB.state), false);
});

test("밸런스의 이른 마감과 남길 양을 확인하고, 리셋권 마감이 미상이어도 부스트에는 영향을 주지 않는다", () => {
    QB.state = {settings:{codex_pace:balance}, runtime:{codex_pace:balance}};
    const early = {...first, pace_deadline:now/1000+600, reserve_5h:15, reserve_7d:20};
    const unset = {...first, pace_deadline:null};
    const unknown = {...first, pace_deadline:0};
    const later = {...first, pace_deadline:balance.until+1};
    for (const lang of ["ko","en"]) {
        QB.lang = lang;
        const at = QB.fmt.whenLong(new Date(early.pace_deadline*1000));
        const text = pace.goal(early,balance);
        assert.ok(text.includes(at) && text.includes("15%") && text.includes("20%"));
        assert.ok(!pace.goal(early,boost).includes(at));
        assert.equal(pace.goal(unknown,boost), "");
        assert.equal(pace.goal(unset,balance), "");
        assert.equal(pace.goal(later,balance), "");
        assert.match(pace.goal(unknown,balance), /밸런스 적용 불가|Balance unavailable/);
        assert.equal(pace.policy(unknown), null);
        assert.equal(pace.policy(unset), balance);
        assert.equal(pace.policy({...early, pace_deadline:now/1000}), null);
        assert.match(pace.afterOverride(unset, early.pace_deadline), /유효하면|if still active/);
        assert.match(pace.afterOverride(early, early.pace_deadline), /CLI/);
        assert.ok(pace.afterOverride(early, early.pace_deadline).includes(at));
        assert.match(pace.afterOverride(unknown, early.pace_deadline), /불확실|uncertain/);
        assert.doesNotMatch(pace.afterOverride({...early, pace_status:"stopped"}, early.pace_deadline-10), /밸런스|Balance/);
        assert.doesNotMatch(pace.afterOverride(unset, balance.until), /밸런스|Balance/);
    }
    QB.state.runtime.codex_pace = boost;
    assert.equal(pace.policy(unknown), boost);
});

test("계정과 속도 설정에서 공급자별로 재로그인 계정만 뒤로 보내고 복구하면 원래 순서로 돌아간다", () => {
    require("../ui/accounts.js");
    const row = (id, state, ok, provider = "codex") => ({id, provider, state, login:{ok}});
    const rows = [row("li", "relogin", false), row("z", "paused", true),
        row("cl", "relogin", false, "claude"), row("b", "drain", true),
        row("d", "paused", false), row("a", "ready", true)];
    const state = {accounts:Object.freeze(rows)};
    const shown = provider => QB.accountsForDisplay(state, provider).map(a => a.id);
    assert.deepEqual(shown("codex"), ["z", "b", "a", "li", "d"]);
    assert.deepEqual(shown("claude"), ["cl"]);
    rows[1].state = "ready";
    rows[3].state = "in_use";
    assert.deepEqual(shown("codex"), ["z", "b", "a", "li", "d"]);
    rows[0].login.ok = true;
    rows[0].state = "ready";
    assert.deepEqual(shown("codex"), ["li", "z", "b", "a", "d"]);
});

test("일시정지 중 재로그인이 필요하면 사용량을 계속 확인한다고 안내하지 않는다", () => {
    require("../ui/accounts.js");
    QB.state = {conversations:[]};
    const paused = {state:"paused",user_state:"paused",windows:[],login:{ok:false}};
    for (const lang of ["ko","en"]) {
        QB.lang = lang;
        assert.match(QB.story({...paused, login:{ok:true}}).join(" "), /사용량은 계속|Usage checks continue/);
        const blocked = QB.story(paused).join(" ");
        assert.match(blocked, /다시 로그인|Sign in again/);
        assert.doesNotMatch(blocked, /사용량은 계속|Usage checks continue/);
    }
});

test("저장 후 현재 적용 대상에서 일부와 전부 중지를 구분한다", () => {
    const p = {...balance, accounts:[first.id,second.id]};
    for (const lang of ["ko","en"]) {
        QB.lang = lang;
        const state = {runtime:{codex_pace:p}, accounts:[{...first},{...second},{id:"cx-other",pace_status:"stopped"}]};
        assert.equal(pace.stoppedNotice(state), "");
        state.accounts[0].pace_status = "stopped";
        assert.match(pace.stoppedNotice(state), /2개 중 1개|1 of 2/);
        state.accounts[1].pace_status = "stopped";
        assert.match(pace.stoppedNotice(state), /2개 모두|all 2/);
        assert.match(pace.stoppedNotice(state), /마감|deadlines/);
        state.runtime.codex_pace = off;
        assert.equal(pace.stoppedNotice(state), "");
    }
});

test("마지막 판정은 적용 효과와 구별하고 알려진 문구만 보인다", () => {
    const codes = ["manual","excluded","waiting","stale","protected","unknown","limited","balanced","fast","standard","keep_fast","unsupported","unconfirmed","stopped","no_slow"];
    for (const lang of ["ko","en"]) {
        QB.lang = lang;
        const words = codes.map(phase => pace.last({pace_status:phase}));
        assert.equal(new Set(words).size, codes.length);
        assert.ok(!words.includes(pace.last({})));
        assert.ok(!words.includes(pace.last({pace_status:"new_code"})));
        assert.ok(!pace.last({pace_status:"new_code"}).includes("new_code"));
        assert.equal(words.some(x => /[가-힣]/.test(x)), lang === "ko");
        assert.ok(!/Last decision|마지막 판정/.test(pace.last({pace_status:"waiting"})));
        assert.match(pace.last({pace_status:"fast"}), /Last decision|마지막 판정/);
        assert.match(pace.last({pace_status:"no_slow"}), /마감 전 소진 가능|may run out early/);
        assert.doesNotMatch(pace.last({pace_status:"no_slow"}), /CLI Fast/);
    }
});
test("전역 우선과 계정 고정 우선은 CLI Fast 감속과 별도로 저장하고 확인한다", () => {
    const fixed = {...first, speed:{mode:"standard",until:balance.until+7200}};
    for (const plan of [boost,balance]) {
        const own = {...plan, account_first:true};
        QB.state = {settings:{codex_pace:plan},runtime:{codex_pace:plan}};
        QB.lang="ko";
        assert.equal(pace.priority(fixed), plan.mode === "boost" ? "전역 부스트 우선" : "전역 밸런스 우선");
        assert.match(pace.overrideNote(fixed,fixed.speed), /고정으로 돌아갑니다/);
        assert.equal(pace.priority({...fixed,id:"other"}), "");
        assert.equal(pace.priority({...fixed,pace_status:"stopped"}), "");
        const held = {...fixed,pace_status:"target_unknown"};
        assert.equal(pace.priority(held), "");
        assert.match(pace.overrideNote(held,held.speed), /보류/);
        assert.match(pace.last(held), /마감 미확인/);
        assert.equal(pace.priority({...fixed,speed:{...fixed.speed,until:now/1000}}), "");
        assert.equal(pace.priority(first), "");
        assert.equal(pace.priority(fixed,own), "계정 표준 고정");
        assert.equal(pace.same(plan,own),false);
        assert.equal(pace.same(plan,{...plan,account_first:false}),true);
        assert.deepEqual(pace.request(pace.form(own)),own);
        assert.deepEqual(pace.request(pace.form({...own,until:now/1000})),off);
        QB.lang="en";
        assert.equal(pace.priority(fixed,own),"Account · Standard");
        assert.match(pace.priority(fixed),/^Global/);
        assert.match(pace.last({pace_status:"pool_unknown"}),/on hold/);
    }
    QB.lang="ko";
});
