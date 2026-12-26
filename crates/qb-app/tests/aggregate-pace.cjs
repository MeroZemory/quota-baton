"use strict";
// node --test crates/qb-app/tests/aggregate-pace.cjs
const test = require("node:test");
const assert = require("node:assert/strict");
globalThis.QB = {pages:{}};
require("../ui/usage.js");
const now = Date.parse("2026-12-26T22:00:00Z"), hour = 3600000;
const iso = h => new Date(now + h*hour).toISOString();
const win = (rate, hours, left = 60, floor = 20, name = "7d") => ({
    name, reserve_field:name, scope:"account", remaining_pct:left, reserve_pct:floor,
    observed_at:iso(0), reset_at:iso(hours),
    pace:{as_of:iso(0), recent_start:iso(-.5), recent_rate:rate, average_rate:.1}
});
const acct = (...windows) => ({provider:"codex", user_state:"active", state:"ready", pool_eligible:true, windows});
const pool = (accounts, h = 0, props = {}) => QB.poolPace({
    accounts, settings:{codex_reset_at:h ? (now + h*hour)/1000 : 0}, ...props
}, "codex", now);

test("요금제와 무관하게 같은 배정 비율에서 두 창을 모두 지키는 배율", () => {
    const a = acct(win(5,2,70,15,"5h"),win(2,12)), b = acct(win(4,4));
    const p = pool([{...a,plan:"pro"},{...b,plan:"plus"}]);
    assert.equal(p.scale,39/24);
    assert.equal(p.n,2);
    assert.equal(p.results[0].field,"7d");
    assert.equal(pool([b,a]).scale,p.scale);
    a.windows[0].reserve_pct = 55;
    assert.equal(pool([a,b]).scale,14/10);
});
test("실제 초기화, 개인, 공통 중 가장 빠른 미래 시각만 적용", () => {
    const a = acct(win(2,12));
    a.quota_policy = {boost_until:now/1000+3600};
    assert.equal(pool([a],4).results[0].until,Date.parse(iso(1)));
    assert.equal(pool([a],.5).results[0].until,Date.parse(iso(.5)));
    assert.equal(pool([a],.5,{runtime:{codex_reset_at:0}}).results[0].until,Date.parse(iso(1)));
    a.quota_policy.boost_until = now/1000;
    assert.equal(pool([a],15).results[0].until,Date.parse(iso(12)));
    a.provider = "claude";
    assert.equal(QB.poolPace({settings:{codex_reset_at:now/1000+3600},accounts:[a]}, "claude", now).results[0].until,Date.parse(iso(12)));
});
test("리셋권 만료 5분 전은 배정 목표이며 실제 회복 시각은 유지", () => {
    const a = acct(win(2,12));
    a.quota_policy = {boost_expiry:true};
    const grant = {usable:true,id:"a",expires_at:iso(1)};
    const r = a.reset = {state:"fresh",count:2,observed_at:iso(0),grants:[{...grant,id:"b",expires_at:iso(7)},grant]};
    assert.equal(pool([a],4).results[0].until,Date.parse(iso(1))-300000);
    assert.equal(pool([a],4).results[0].reset,Date.parse(iso(12)));
    for (const patch of [{unknown:true},{count:1},{refusal:"hold"},{state:"stale"},{observed_at:iso(-.5)},
        {grants:[grant,grant]},{grants:[{...grant,expires_at:iso(.05)},r.grants[0]]}]) {
        assert.equal(pool([{...a,reset:{...r,...patch}}],4).results[0].until,Date.parse(iso(4)));
    }
});
test("한 계정의 빠른 소진과 전체 공백, 시차를 둔 회복을 구별", () => {
    const a = acct(win(40,2)), b = acct(win(10,6)), c = acct(win(1,9));
    assert.equal(pool([a,c]).status,"balance");
    assert.equal(pool([a,b]).status,"watch");
    b.windows[0].pace.recent_rate = 30;
    assert.equal(pool([a,b]).status,"slow");
    assert.equal(pool([a,b],0,{providers:[{provider:"codex",earliest_back:{at:iso(1)}}]}).status,"watch");
    assert.equal(pool([a,b],.5).status,"room");
});
test("유연 하한의 조건부 사용과 절대 소진을 구분하고 조건부 여유로 가속하지 않음", () => {
    const a = acct(win(7,2,20,10));
    assert.equal(pool([a]).status,"slow");
    a.quota_policy = {soft_7d:true};
    assert.equal(pool([a]).status,"conditional");
    assert.equal(pool([a]).scale,null);
    a.windows[0].pace.recent_rate = 30;
    assert.equal(pool([a]).status,"slow");
    a.windows[0].pace.recent_rate = .1;
    a.windows[0].remaining_pct = 10;
    assert.equal(pool([a]).status,"conditional");
    a.windows[0].remaining_pct = 60;
    assert.equal(pool([a]).scale,49/.2);
});
test("공백, 오래된 값, 불완전한 관측에서 가속 보류", () => {
    const a = acct(win(1,6));
    for (const patch of [{stale:true},{observed_at:iso(-.1)},{observed_at:iso(1)},{remaining_pct:null},
        {reset_at:iso(0)},{pace:null},{pace:{recent_rate:0,as_of:iso(0)}}]) {
        const p = pool([a,acct({...a.windows[0], ...patch})]);
        assert.equal(p.scale,null);
        assert.equal(p.status,"partial");
    }
    assert.equal(pool([acct()]).status,"partial");
    assert.equal(pool([acct(win(1,2),win(3,4))]).status,"partial");
    assert.equal(pool([{...a,pool_eligible:null}]).status,"partial");
});
test("최근 관측이 회차 평균보다 우선하고 측정 공백을 보정", () => {
    const w = win(10,6);
    assert.equal(pool([acct(w)]).status,"slow");
    w.pace.recent_rate = 2;
    w.observed_at = iso(-.05);
    assert.ok(Math.abs(pool([acct(w)]).scale - (39*.9/2-.05)/6)<1e-9);
    for (const patch of [{recent_changing:true},{truncated:true},{recent_rate:null}]) {
        assert.equal(pool([acct({...w,pace:{...w.pace,...patch}})]).scale,null);
    }
});
test("휴면·유료·배정 불가·모델별 한도 제외, 크레딧 보호 하한 반영", () => {
    const a = acct(win(1,4,10,0),{...win(99,9),scope:"model"});
    const excluded = [{state:"reserve"},{user_state:"paused"},{drain:true},{credits:{in_use:true}},
        {pool_eligible:false},{state:"relogin"},{user_state:"disabled"}].map(o=>({...a,...o}));
    assert.equal(pool(excluded).status,"off");
    const p = pool([...excluded,{...a,credits:{guard:true}}]);
    assert.equal(p.scale,2);
    assert.equal(p.n,1);
    assert.equal(p.excluded,excluded.length);
});

test("5시간 창이 먼저 초기화돼도 주간 고정 한도가 풀리지 않음", () => {
    const a = acct(win(10,1,90,0,"5h"), win(4,12,22,20));
    const b = acct(win(2,12,23,20));
    const p = pool([a,b]);
    assert.equal(p.status,"slow");
    assert.equal(p.reviewAt,Date.parse(iso(1)));
    assert.equal(p.recovery,Date.parse(iso(12)));
    assert.equal(pool([a,b,{...acct(),state:"reserve",state_until:iso(1)}]).status,"watch");
    assert.equal(pool([a,b,{...acct(),state:"quota",state_until:null}]).status,"watch");
});

test("Claude와 Codex 공통 일정은 서로 독립적이고 실행값이 저장값보다 우선", () => {
    const a = acct(win(10,12)), b = {...acct(win(2,12)),provider:"claude"};
    const t = hours => Date.parse(iso(hours))/1000;
    const state = {settings:{codex_reset_at:t(3),claude_reset_at:t(6)},accounts:[a,b]};
    const check = provider => QB.poolPace(state,provider,now);
    assert.equal(check("codex").common,t(3)*1000);
    assert.equal(check("claude").common,t(6)*1000);
    state.runtime={claude_reset_at:0,codex_reset_at:t(7)};
    assert.equal(check("codex").common,t(7)*1000);
    assert.equal(check("claude").common,Infinity);
    assert.equal(check("claude").results[0].plan,null);
    assert.equal(QB.poolPace(state,"codex",t(7)*1000).common,Infinity);
});
test("배정은 이른 개인 마감, 통합 전망은 공통 시각 또는 현 회차 종료까지", () => {
    const a = {...acct(win(10,6)),quota_policy:{boost_until:Date.parse(iso(2))/1000}};
    const result = pool([a],5).results[0];
    assert.equal(result.until,Date.parse(iso(2)));
    assert.equal(result.plan.until,Date.parse(iso(5)));
    assert.equal(result.plan.needed,8);
    assert.equal(result.plan.kind,"enough");
    const sooner = pool([a],10).results[0].plan;
    assert.equal(sooner.until,Date.parse(iso(6)));
    assert.equal(sooner.needed,40/6);
    assert.equal(pool([a],3).results[0].plan.kind,"behind");
});
test("주간과 5시간의 중복과 제약, 조건부·보호 하한", () => {
    const fast = acct(win(20,3,30,10,"5h"),win(10,8));
    const plan = a => pool([a],6).results[0].plan;
    assert.equal(plan(fast).kind,"limited");
    assert.equal(plan(fast).needed,40/6);
    fast.windows[0].pace.recent_rate=1;
    assert.equal(plan(fast).kind,"enough");
    fast.windows.pop();
    assert.equal(plan(fast).field,"5h");
    assert.equal(plan(fast).needed,20/3);
    fast.quota_policy={soft_5h:true};
    fast.windows[0].remaining_pct=9;
    assert.equal(plan(fast).kind,"met");
    assert.equal(plan(fast).needed,0);
    assert.equal(plan({...acct(win(1,6,7,0)),credits:{guard:true}}).needed,1);
});
test("표본이 없거나 변동 중인 계정으로 목표 달성을 확정하지 않음", () => {
    const a = acct(win(10,8));
    a.windows[0].pace.recent_changing=true;
    assert.equal(pool([a],4).results[0].plan.kind,"uncertain");
    a.windows[0].pace = null;
    assert.equal(pool([a],4).results[0].plan,undefined);
    assert.equal(pool([],4).n,0);
    assert.equal(pool([],4).common,Date.parse(iso(4)));
});

test("검증된 무기한 리셋권과 기한 있는 장이 섞이면 기한 있는 장 우선", () => {
    const grant = {usable:true,id:"a",expires_at:iso(1)};
    const a = {...acct(win(2,8)), quota_policy:{boost_expiry:true},
        reset:{state:"fresh",observed_at:iso(0),count:2,grants:[{...grant,id:"b",expires_at:null}, grant]}};
    assert.equal(pool([a],4).results[0].until,Date.parse(iso(1))-300000);
    a.reset.grants[0].usable = false;
    assert.equal(pool([a],4).results[0].until,Date.parse(iso(4)));
    a.reset.grants = [{...grant,expires_at:null},{...grant,id:"b",expires_at:null}];
    assert.equal(pool([a],4).results[0].until,Date.parse(iso(4)));
});
test("주간 목표를 못 채우는 계정의 5시간 제약도 함께 표시", () => {
    const a = acct(win(20,2,20,10,"5h"),win(4,12,60,20));
    const p = pool([a],3).results[0].plan;
    assert.equal(p.kind,"behind");
    assert.equal(p.limitedUntil,Date.parse(iso(2)));
});
