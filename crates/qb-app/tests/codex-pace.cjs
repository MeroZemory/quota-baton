"use strict";
// node --test crates/qb-app/tests/codex-pace.cjs
const test = require("node:test");
const assert = require("node:assert/strict");
globalThis.window = globalThis;
const now = Date.parse("2026-12-28T03:30:00Z");
globalThis.QB = {now:() => now};
require("../ui/text.js");
require("../ui/ui.js");
require("../ui/codex-pace.js");
const pace = QB.codexPace;
const first = {id:"cx-01aaab"}, second = {id:"cx-01aabb"}, accounts = [first,second];
const off = {mode:"off", until:0, slow_fast:false, accounts:[]};
const balance = {mode:"balance", until:now/1000 + 3607, slow_fast:false, accounts:[first.id]};
const boost = {...balance, mode:"boost"};

test("예약분 지원 코어의 새 기간만 예약분까지 사용하고 저장한 선택과 속도 권한은 유지한다", () => {
    const capableOff = {...off, use_reserve:false};
    for (const plan of [balance, boost]) {
        const {mode} = plan;
        const saved = {...plan, use_reserve:false, account_first:true};
        const enabled = {...saved, use_reserve:true};
        for (const seed of [capableOff, {...saved, until:now/1000}]) {
            const initial = pace.form(seed);
            assert.deepEqual(pace.request(initial), capableOff);
            assert.deepEqual(initial.accounts, []);
            const value = pace.request({...initial, mode, date:pace.form(plan).date, accounts:[first.id]});
            assert.equal(value.use_reserve, true);
            assert.equal(value.slow_fast, mode === "balance");
        }
        assert.deepEqual(pace.request(pace.form(saved)), saved);
        assert.deepEqual(pace.request(pace.form(saved,capableOff)), saved, "재시작 후 다시 적용해도 완화하지 않는다");
        assert.deepEqual(pace.request({...pace.form(saved),use_reserve:true}), enabled);
        assert.deepEqual(pace.request({...pace.form(enabled),use_reserve:false}), saved);
        assert.deepEqual(pace.request({...pace.form(enabled),mode:"off"}), capableOff);
        assert.equal(pace.same(enabled,saved),false);
        assert.equal(pace.same(enabled,plan),false);
        assert.equal(pace.same(enabled,{...enabled}),true);
    }
});

test("구 코어에 예약분 옵션을 제안하거나 지원하지 않는 필드를 보내지 않는다", () => {
    for (const p of [off, balance, boost]) {
        assert.equal("use_reserve" in pace.form(p),false);
        assert.deepEqual(pace.request(pace.form(p)),p);
        assert.deepEqual(pace.request(pace.form({...p,use_reserve:false}, p)),p);
        assert.deepEqual(pace.request(pace.form(p, {...p,use_reserve:false})),p);
    }
});

test("적용 안내와 계정별 미리보기에서 예약분, 유연·고정과 100% 차단을 구별한다", () => {
    const account = {...first, reserve_5h:50, reserve_7d:40, quota_policy:{soft_5h:false,soft_7d:true}};
    for (const lang of ["ko","en"]) {
        QB.lang = lang;
        const notice = pace.reserveHelp(true);
        for (const term of [/5시간|5-hour/, /주간|weekly/, /유연|flexible/, /고정|fixed/, /1–99%/, /100%/, /크레딧|credits/, /결제|charges/])
            assert.match(notice,term);
        assert.match(pace.reserveHelp(false),/일부|part of/);
        for (const plan of [balance,boost]) {
            const selected = {...plan,use_reserve:true};
            const withReserve = pace.goal(account,selected);
            assert.match(withReserve,/예약분 포함|Reserves included/);
            assert.match(withReserve,/고정 50%|Fixed 50%/);
            assert.match(withReserve,/유연 40%|Flexible 40%/);
            assert.doesNotMatch(withReserve,/남길 양|Keep/);
            assert.match(pace.goal(account,{...selected,use_reserve:false}),/남길 양|Keep/);
            assert.doesNotMatch(pace.goal({...account,id:second.id},selected),/예약분 포함|Reserves included/);
            const blocked = pace.goal({...account,reserve_5h:100},selected);
            assert.match(blocked,/100% 차단|100% block/);
            assert.doesNotMatch(blocked,/예약분 포함|Reserves included/);
        }
    }
    QB.lang = "ko";
});

const reserveAccount = () => ({
    ...first, provider:"codex", user_state:"active", state:"ready", pool_eligible:true,
    reserve_5h:50, reserve_7d:40, quota_policy:{soft_5h:false,soft_7d:true},
    pace_uses_reserve:true, pace_reserve_until:balance.until,
    reserve_status:{short:null,weekly:null,new_allowed:true,assigned_allowed:true,inflight:0},
    windows:[{name:"7d",reserve_field:"7d",scope:"account",reserve_pct:0,remaining_pct:60,
        observed_at:new Date(now).toISOString(), reset_at:new Date(now+86400000).toISOString(),
        pace:{as_of:new Date(now).toISOString(),recent_start:new Date(now-1800000).toISOString(),recent_rate:5}}]
});

test("실제 적용 중인 계정만 예약분을 포함하고 중지·제외·재시작·만료 시 저장 기준으로 돌아간다", () => {
    require("../ui/accounts.js");
    const a = reserveAccount(), w = a.windows[0];
    const plan = {...balance,use_reserve:true};
    QB.state = {settings:{codex_pace:plan},runtime:{codex_pace:plan}};
    assert.equal(pace.reserveUntil(a),plan.until);
    assert.equal(pace.reserveFloor(a,w),0);
    assert.match(pace.goal(a,plan,false),/예약분 포함/);
    assert.equal(QB.reserveView(a,true),null, "두 창의 예약분을 포함할 때 판정 누락으로 오인하지 않는다");
    assert.deepEqual(QB.reserveInputs(a),{"5h":"50","7d":"40",soft_5h:false,soft_7d:true});
    assert.match(QB.reserveEffect(a,w,false,true)[0],/예약분 포함/);
    assert.match(QB.reserveEffect(a,w,true,true)[0],/저장값 40% 유연/);
    assert.match(QB.reserveEffect(a,w,false,false)[0],/확인 필요/);
    assert.match(QB.reserveView(a,false).headline,/확인 필요/);
    assert.equal(pace.reserveUntil({...a,pace_uses_reserve:false}),0);
    assert.equal(pace.reserveFloor({...a,pace_uses_reserve:false},w),40);
    assert.equal(pace.reserveFloor({...a,reserve_7d:100},w),100);
    assert.doesNotMatch(pace.goal({...a,pace_uses_reserve:false},plan,false),/예약분 포함/);
    for (const changes of [{id:second.id}, {pace_status:"stopped"}, {pace_status:"target_unknown"},
        {pace_deadline:now/1000}, {pace_reserve_until:now/1000}, {pace_reserve_until:null}, {pace_reserve_until:undefined}]) {
        const stopped = {...a,...changes};
        assert.equal(pace.reserveUntil(stopped),0);
        assert.equal(pace.reserveFloor(stopped,w),40);
        assert.doesNotMatch(pace.goal(stopped,plan,false),/예약분 포함/);
    }
    assert.equal(pace.reserveFloor(a,w,QB.state,plan.until*1000),40);
    QB.state.runtime.codex_pace = {...off,use_reserve:false};
    assert.equal(pace.reserveUntil(a),0);
    assert.equal(pace.reserveFloor(a,w),40);
    assert.equal(w.reserve_pct,0);
});

test("7일만 관측해도 실제 예약분과 크레딧 보호를 반영하고 한시 적용 이후로 소진을 연장하지 않는다", () => {
    require("../ui/usage.js");
    const a = reserveAccount();
    const plan = {...balance, until:now/1000+7200,use_reserve:true};
    a.pace_reserve_until = plan.until;
    const state = {settings:{codex_reset_at:now/1000+14400}, runtime:{codex_pace:plan},accounts:[a]};
    const forecast = () => QB.poolPace(state,"codex",now).results[0].plan;
    assert.equal(forecast().floor,0);
    assert.equal(forecast().soft,false);
    assert.equal(forecast().needed,30);
    assert.equal(forecast().until,plan.until*1000);
    assert.equal(forecast().eta,null);
    a.credits = {guard:true};
    assert.equal(forecast().floor,1);
    assert.equal(forecast().protected,true);
    assert.equal(forecast().needed,29.5);
    a.pace_status = "stopped";
    assert.equal(forecast().floor,40);
    assert.equal(forecast().soft,true);
    assert.equal(forecast().needed,5);
    a.quota_policy.soft_7d = false;
    assert.equal(forecast().soft,false);
    assert.equal(forecast().floor,40);
    a.reserve_7d = 100;
    a.windows[0].reserve_pct = 100;
    assert.equal(forecast(),undefined);
});

test("공통 일정 4시간, 초기화 7시간이어도 예약분은 계정별로 허용한 1시간까지만 계산한다", () => {
    require("../ui/usage.js");
    const hour = 3600000, at = n => (now+n*hour)/1000;
    for (const mode of ["balance","boost"]) {
        const a = reserveAccount();
        a.pace_reserve_until = at(1);
        const w = a.windows[0];
        w.reset_at = new Date(at(7)*1000).toISOString();
        w.pace.recent_rate = 20;
        const b = {...a,id:second.id,pace_uses_reserve:false,pace_reserve_until:null,
            windows:[{...w,reserve_pct:40}]};
        const plan = {mode,accounts:[a.id,b.id],until:at(3),use_reserve:true,slow_fast:false};
        const state = {settings:{codex_reset_at:at(4)},runtime:{codex_pace:plan},accounts:[a,b]};
        QB.state = state;
        const pool = () => QB.poolPace(state,"codex",now);
        assert.equal(pace.reserveUntil(a,state,now),at(1));
        for (const lang of ["ko","en"]) {
            QB.lang = lang;
            assert.ok(pace.goal(a,plan,false).includes(QB.fmt.whenLong(new Date(at(1)*1000))));
        }
        QB.lang = "ko";
        assert.equal(pace.reserveFloor(a,w,state,at(1)*1000-1),0);
        assert.equal(pace.reserveFloor(a,w,state,at(1)*1000),40);
        const [early,later] = pool().results;
        assert.equal(early.plan.until,at(1)*1000);
        assert.equal(early.plan.kind,"behind");
        assert.equal(early.plan.needed,60);
        assert.equal(early.plan.eta,null);
        assert.equal(later.plan.until,at(4)*1000);
        assert.equal(later.plan.kind,"enough");
        assert.equal(later.plan.floor,40);
        assert.equal(pool().common,at(4)*1000);
        assert.equal(pool().completion.factor,3);
        const reading = w.pace;
        w.pace = null;
        const unmeasured = pool().results[0];
        assert.equal(unmeasured.kind,"unknown");
        assert.equal(unmeasured.reserveEnd,at(1)*1000);
        w.pace = reading;
        plan.until = at(1);
        a.pace_reserve_until = at(2);
        assert.equal(pool().results[0].plan.until,at(1)*1000);
        w.reset_at = new Date(at(.5)*1000).toISOString();
        assert.equal(pool().results[0].plan.until,at(.5)*1000);
    }
});

test("두 한도 모두 예약분을 포함해도 먼저 소진될 5시간 한도와 100% 차단은 남는다", () => {
    require("../ui/accounts.js");
    require("../ui/usage.js");
    const a = reserveAccount();
    const short = {...a.windows[0],name:"5h",reserve_field:"5h",remaining_pct:5,
        reset_at:new Date(now+7200000).toISOString(),pace:{...a.windows[0].pace,recent_rate:25}};
    a.windows.push(short);
    const plan = {...boost,use_reserve:true};
    QB.state = {settings:{codex_reset_at:plan.until},runtime:{codex_pace:plan},accounts:[a]};
    const forecast = () => QB.poolPace(QB.state,"codex",now).results[0].plan;
    assert.equal(forecast().floor,0);
    assert.equal(forecast().limitedUntil,Date.parse(short.reset_at));
    a.reserve_5h = short.reserve_pct = 100;
    a.reserve_status = {short:{cause:"full",flexible:true,new_allowed:false,assigned_allowed:false},
        weekly:null,new_allowed:false,assigned_allowed:false};
    assert.equal(forecast(),undefined);
    assert.match(QB.reserveView(a,true).headline,/5시간 고정 · 다음 요청 차단/);
    assert.doesNotMatch(QB.reserveEffect(a,short,false,true)[0],/예약분 포함/);
});

const mockDocument = context => {
    require("../ui/accounts.js");
    require("../ui/usage.js");
    class Element {
        constructor(tag) { this.tag = tag; this.attrs = {}; this.children = []; }
        dataset = {};
        classList = {add() {}};
        style = {setProperty() {}};
        append(...items) { this.children.push(...items); }
        prepend(...items) { this.children.unshift(...items); }
        replaceChildren(...items) { this.children = items; }
        setAttribute(k,v) { this.attrs[k] = v; }
        addEventListener(k,fn) { this[k] = fn; }
        cloneNode() { return this; }
        get textContent() { return this.children.map(x => x.textContent ?? x).join(""); }
        set textContent(v) { this.children = [v]; }
        find(fn) { return fn(this) ? this : this.children.map(x => x.find?.(fn)).find(Boolean); }
        querySelector(tag) { return this.find(n => n.tag === tag); }
    }
    globalThis.Node = Element;
    globalThis.document = {createElement:tag => new Element(tag), createElementNS:(_,tag) => new Element(tag), querySelector:() => null};
    context.after(() => {
        delete globalThis.Node;
        delete globalThis.document;
    });
};

test("사용량 요약은 측정값이 없어도 예약분 종료와 공통 일정을 따로 보여 준다", context => {
    mockDocument(context);
    const at = n => now/1000 + n*3600;
    const a = {...reserveAccount(),name:{main:"A"},pace_reserve_until:at(1)};
    const plan = {...boost,until:at(3),use_reserve:true};
    QB.state = {settings:{codex_reset_at:at(4)},runtime:{codex_pace:plan},accounts:[a]};
    QB.route = {page:"usage"};
    context.after(() => { delete QB.route; QB.lang = "ko"; });
    context.mock.method(QB,"resetCountdown",() => null);
    const watch = context.mock.method(pace,"watch",() => {});
    const reading = a.windows[0].pace;
    for (const sample of [reading,null]) {
        a.windows[0].pace = sample;
        for (const lang of ["ko","en"]) {
            QB.lang = lang;
            const {guide} = QB.paceIndicator({provider:"codex"});
            const note = guide.find(n => n.className === "reset-earlier").textContent;
            assert.match(note,/예약분 사용 종료|Reserve use ends/);
            assert.ok(note.includes(QB.fmt.whenLong(new Date(at(1)*1000))));
            assert.ok(guide.textContent.includes(QB.fmt.whenLong(new Date(at(4)*1000))));
            assert.deepEqual(watch.mock.calls.at(-1).arguments,[at(1)]);
        }
    }
});

test("화면에서 예약분 선택과 경고를 확인한 뒤 적용할 때만 새 옵션을 전송한다", async context => {
    // 설정 화면의 실제 버튼과 입력 이벤트를 연결한다. 호스트·브라우저 없이 전송값만 기록한다.
    mockDocument(context);
    context.after(() => {
        delete QB.run;
        delete QB.redraw;
        delete QB.drafts;
    });
    const capped = {...off,use_reserve:false};
    QB.state = {settings:{codex_pace:capped,codex_reset_at:balance.until},runtime:{codex_pace:capped},
        accounts:[{...reserveAccount(),name:{main:"A"},pace_uses_reserve:false}]};
    QB.drafts = new Map();
    let screen;
    const sent = [];
    QB.run = async (op,args) => { sent.push([op,args]); return null; };
    QB.redraw = () => { screen = pace.settings(QB.state); };
    const button = key => screen.find(n => n.attrs["data-key"] === key);
    const notice = () => screen.find(n => n.attrs.id === "pace-reserve-note");
    QB.redraw();
    assert.equal(notice(),undefined);
    button("pace:balance").click();
    button("pace:copy").click();
    button("pace:all").click();
    assert.equal(button("pace-reserve:use").attrs["aria-pressed"],"true");
    assert.equal(button("pace:save").attrs["aria-describedby"],notice().attrs.id);
    assert.match(notice().textContent,/유연·고정 1–99%/);
    assert.ok(screen.textContent.indexOf(notice().textContent) < screen.textContent.indexOf("속도 조절 적용"));
    assert.match(screen.textContent,/적용 시 예약분 포함/);
    assert.equal(sent.length,0);
    await button("pace:save").click();
    assert.deepEqual(sent[0],["codex_pace",{...balance,use_reserve:true,slow_fast:true}]);
    button("pace-reserve:keep").click();
    assert.match(screen.textContent,/적용 시 남길 양/);
    assert.equal(button("pace:slow").attrs["aria-checked"],"true");
    button("pace:boost").click();
    assert.equal(button("pace-reserve:keep").attrs["aria-pressed"],"true");
    await button("pace:save").click();
    assert.deepEqual(sent[1],["codex_pace",{...boost,use_reserve:false}]);
    QB.state.runtime.codex_pace = QB.state.settings.codex_pace = off;
    QB.redraw();
    assert.equal(button("pace:save").disabled,true);
    button("pace:cancel").click();
    button("pace:boost").click();
    assert.equal(notice(),undefined);
    assert.equal(button("pace-reserve:use"),undefined);
});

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

test("새 계획의 목표와 최종 종료를 분리하고 기존 계획은 연장하지 않는다", () => {
    for (const p of [balance, boost]) {
        const fresh = pace.form(off, off, 10800);
        assert.equal(fresh.after_goal, true);
        const d = {...pace.form(p), after_goal:true};
        const x = pace.request(d);
        assert.equal(x.until, p.until+10800);
        assert.equal(pace.issues(d,accounts),"");
        assert.deepEqual(pace.request(pace.form(x,x,10800)),x);
        assert.equal(pace.same(x,{...x,after_goal:false}),false);
        assert.deepEqual(pace.request({...d,after_goal:false}),p);
        assert.deepEqual(pace.request(pace.form(p,p,10800)),p);
        assert.equal(pace.active(x,p.until*1000),x);
        assert.equal(pace.active(x,x.until*1000),null);
        assert.equal(pace.form(off).after_goal,undefined);
        assert.deepEqual(pace.request({...d,mode:"off"}),off);
    }
});

test("유예 중에는 종료 시각을 늘리지 않고 재적용하거나 예약분 사용을 취소할 수 있다", () => {
    const p = {...balance, until:now/1000 + 9000, after_goal:true, use_reserve:true};
    const d = pace.form(p,p,10800);
    assert.equal(pace.issues(d,accounts,p),"");
    assert.equal(pace.issues({...d,use_reserve:false},accounts,p),"");
    assert.ok(pace.issues(d,accounts));
    assert.equal(pace.request(d).until,p.until);
});
