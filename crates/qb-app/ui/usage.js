"use strict";
// Usage: what was left over the past 19 hours and the forecast for the next 5.
(() => {
    const {t, h, s, icon, button, fmt} = QB;
    const W = QB.words;
    QB.sharedReset = (state, provider) => {
        const field = provider + "_reset_at";
        const seconds = state.runtime?.[field] ?? state.settings[field];
        return Number.isSafeInteger(seconds) && seconds > 0 && Number.isFinite(new Date(seconds * 1000).getTime())
            ? seconds * 1000 : 0;
    };

    QB.creditDeadline = (a, now) => {
        const r = a.reset;
        const at = Date.parse(r?.observed_at);
        if (a.provider !== "codex" || r?.state !== "fresh" || !(at <= now && now - at < 300000) ||
            r.refusal || r.unknown || !r.count || r.count !== r.grants?.length ||
            !r.grants.every(g => g.usable && g.id && (g.expires_at === null || Date.parse(g.expires_at) > now)) ||
            new Set(r.grants.map(g => g.id)).size !== r.count) return 0;
        // 코어가 사용 가능하다고 확인한 목록에서만 무기한(null)을 마지막에 둔다.
        const first = Math.min(...r.grants.map(g => g.expires_at === null ? Infinity : Date.parse(g.expires_at)));
        return Number.isFinite(first) && first - 300000 > now ? first - 300000 : 0;
    };

    // 공통 일정까지 현 회차에서 남겨 둘 양에 도달할지 본다. 두 창을 더하지 않는다.
    // 더 이른 개인 마감은 배정에만 적용한다. 공통 일정이 실제 회복을 보장하지 않는다.
    const byReset = (rows, common, now) => {
        if (!Number.isFinite(common)) return null;
        const long = rows.filter(r => r.field === "7d");
        const short = rows.filter(r => r.field === "5h");
        if (long.length > 1 || short.length > 1) return null;
        const goal = long[0] || short[0];
        // 한시 허용이 끝나면 예약분까지 계속 쓸 수 있다고 예측하지 않는다.
        const {reserveEnd} = goal;
        const until = Math.min(common, goal.reset, reserveEnd);
        const hours = (until - now) / 3600000;
        const needed = goal.available / hours;
        const result = {field:goal.field, floor:goal.floor, soft:goal.soft, recent:goal.recent, reserveEnd,
            rate:goal.rate, needed, until, uncertain:goal.uncertain, protected:goal.protected};
        if (!needed) return {...result, kind:"met", factor:0, eta:now, remaining:0};
        const first = short[0];
        const factor = needed / goal.rate;
        // 지금은 막히지 않아도 목표 속도로 올리면 5시간 한도에 먼저 닿을 수 있다.
        // 첫 회복 뒤에도 같은 작업 비중을 유지할지는 알 수 없다.
        const blocked = speed => first.earliest - now <= (Math.min(until, first.reset) - now) * speed &&
            first.earliest < goal.latest;
        if (long.length && first && (blocked(1) || blocked(factor))) {
            return {...result, kind:goal.earliest > until ? "behind" : "limited", limitedUntil:first.reset,
                flexible:first.soft, acceleratingOnly:!blocked(1), factor:null, eta:null, remaining:null};
        }
        const eta = now + goal.available / goal.rate * 3600000;
        const remaining = Math.max(0, goal.available - goal.rate * hours);
        const kind = goal.latest <= until ? "enough" : goal.earliest > until ? "behind" : "uncertain";
        // 현 회차가 끝나면 같은 잔량을 이어 쓸 수 없다.
        return {...result, kind, factor, remaining, eta:eta <= Math.min(goal.reset,reserveEnd) ? eta : null};
    };

    // 같은 배정 비중에서 모든 목표를 만족하려면 가장 큰 필요 배율을 충족해야 한다.
    // 회차 마감이 다르면 그 계정이 시간상 마지막으로 끝나는 계정과 다를 수 있다.
    const completion = (results, common) => {
        if (!Number.isFinite(common)) return null;
        const incomplete = results.some(r => !r.plan);
        const plans = results.filter(r => r.plan);
        const has = kind => plans.some(r => r.plan.kind === kind);
        const blocked = plans.some(r => r.plan.limitedUntil);
        const kind = !results.length ? "off" : has("behind") ? "behind" : blocked ? "limited" :
            incomplete || has("uncertain") ? "uncertain" : has("enough") ? "enough" : "met";
        const approximate = plans.some(r => r.plan.uncertain);
        const base = {kind, approximate, incomplete, factor:null, id:null, remaining:null, eta:null};
        if (!plans.length || incomplete || blocked || kind === "met") return base;
        const peak = plans.reduce((a,b) => a.plan.factor >= b.plan.factor ? a : b);
        const eta = plans.every(r => Number.isFinite(r.plan.eta)) ? Math.max(...plans.map(r => r.plan.eta)) : null;
        return {...base, factor:peak.plan.factor, id:peak.id, remaining:peak.plan.remaining, eta};
    };

    // 마감 예측용 보완치. 주기적인 관측점이 없던 이전 버전의 이력도 읽는다.
    const historyRate = (history, id, w, at, hours) => {
        if (!history || history.truncated || !id) return null;
        const a = history.accounts?.find(x => x.account === id);
        const series = a?.windows?.filter(x => x.name === w.name);
        if (a?.truncated || series?.length !== 1) return null;
        const start = at - hours * 3600000, line = series[0];
        // 과거의 변화 시점부터 회차 경계와 명시적인 공백을 확인한다.
        const index = line.points.findLastIndex(([t]) => Date.parse(t) <= start);
        if (index < 0) return null;
        const [stamp, first] = line.points[index], anchor = Date.parse(stamp);
        if (line.resets?.some(t => Date.parse(t) >= anchor && Date.parse(t) <= at) ||
            a.credits_spans?.some(([l,r]) => Date.parse(l) <= at && Date.parse(r) >= anchor)) return null;
        let last = first, changes = 0, previous = -Infinity;
        for (let i = index; i < line.points.length; i++) {
            const [time, left] = line.points[i], t = Date.parse(time);
            if (t > at) break;
            if (!(t > previous) || !Number.isFinite(left) || left < 0 || left > 100 || left > last) return null;
            previous = t;
            if (left < last) changes++;
            last = left;
        }
        // 트레이 잔량은 사용률을 반올림한 뒤 100에서 뺀다. 이력 차이는 소수점을 유지한다.
        const matches = 100 - Math.round(100 - last) === w.remaining_pct;
        return matches && changes >= 2 && first - last >= 2 ? (first - last) / hours : null;
    };

    // 5분 조회에 최대 30초 분산과 스케줄러 대기가 붙는다. 표시만 여유를 두고
    // 마감 판단에는 기존 5분 기준을 적용한다.
    const hour = 3600000, paceMaxAge = 360000;
    const fresh = (at, now, limit = 300000) => at <= now && now - at < limit;
    let paceTimer, paceDue = Infinity;
    const refreshPaceAt = at => {
        if (at >= paceDue) return;
        clearTimeout(paceTimer);
        paceDue = at;
        paceTimer = setTimeout(() => {
            paceDue = Infinity;
            if (document.querySelector(".usage-pace,.acct-pace")) QB.refresh();
        }, Math.max(1, at - QB.now()));
    };
    // 코어의 최근 속도는 공백 안의 값을 보간할 수 있다. 확인할 수 없는
    // 구간과 겹치면 공백 이후의 관측만으로 다시 계산한다.
    const interrupted = (history, id, name, start, at) => {
        const account = history?.accounts?.find(a => a.account === id);
        const line = account?.windows?.find(w => w.name === name);
        if (!line) return false;
        if (line.resets?.some(t => Date.parse(t) > start && Date.parse(t) <= at) ||
            account.credits_spans?.some(([l,r]) => Date.parse(l) <= at && (!r || Date.parse(r) >= start))) return true;
        let next = at;
        for (let i = line.points.length - 1; i >= 0 && next > start; i--) {
            const [stamp, left] = line.points[i], time = Date.parse(stamp);
            if (time > at) continue;
            if (next - time > gapAfter || (time >= start && !Number.isFinite(left))) return true;
            next = time;
        }
        return next - start > gapAfter;
    };
    const recentRate = (w, at, now) => {
        const sample = w.pace;
        const start = Date.parse(sample?.recent_start), asOf = Date.parse(sample?.as_of);
        if (!(at <= asOf && asOf <= now && at - start >= 600000) ||
            !Number.isFinite(sample?.recent_rate) || sample.recent_rate < 0) return null;
        // 실제 관측까지의 시간으로 환산한다. 마지막 관측 이후는 소비량을 알 수 없다.
        return {rate:sample.recent_rate * (asOf - start) / (at - start), span:at - start};
    };
    // 증가가 드문 계정은 예측용 표본이 부족할 수 있다. 이때는 연속해서
    // 확인한 실제 두 끝점 사이의 변화만 읽는다. 마감 예측에는 쓰지 않는다.
    const observedRate = (history, id, w, at) => {
        if (!id || !history || history.truncated) return null;
        const a = history.accounts?.find(x => x.account === id);
        const lines = a?.windows?.filter(x => x.name === w.name);
        if (a?.truncated || lines?.length !== 1 || lines[0].truncated) return null;
        const line = lines[0];
        let start = at, end, first, last, count = 0;
        for (let i = line.points.length - 1; i >= 0; i--) {
            const [stamp, left] = line.points[i], time = Date.parse(stamp);
            if (time > at) continue;
            if (!Number.isFinite(time) || at - time > hour / 2 || start - time > gapAfter ||
                !Number.isFinite(left) || left < 0 || left > 100 || (count && (time >= start || left < first))) break;
            if (!count) { end = time; last = left; }
            start = time;
            first = left;
            count++;
        }
        const span = end - start;
        if (count < 3 || at - end >= paceMaxAge || span < 600000 || 100 - Math.round(100 - last) !== w.remaining_pct ||
            line.resets?.some(t => Date.parse(t) > start && Date.parse(t) <= at) ||
            a.credits_spans?.some(([l,r]) => Date.parse(l) <= at && (!r || Date.parse(r) >= start))) return null;
        return {rate:(first - last) * hour / span, span, expires:end + paceMaxAge};
    };
    QB.windowPace = (a, w, history, now = QB.now()) => {
        const at = Date.parse(w.observed_at), reset = Date.parse(w.reset_at);
        if (w.scope !== "account" || w.stale || a.login?.ok === false || a.user_state !== "active" ||
            !fresh(at, now, paceMaxAge) || !(reset > now) ||
            !Number.isFinite(w.remaining_pct) || w.remaining_pct < 0 || w.remaining_pct > 100 ||
            a.state === "credits" || a.credits?.in_use) return null;
        const expires = Math.min(reset, at + paceMaxAge);
        const sample = recentRate(w, at, now);
        if (sample && !w.pace.truncated && !interrupted(history, a.id, w.name, at - sample.span, at))
            return {...sample, expires};
        const observed = observedRate(history, a.id, w, at);
        return observed && observed.expires > now ? {...observed, expires:Math.min(observed.expires, expires)} : null;
    };
    const longWindow = (a, w) => w.scope === "account" &&
        (["7d", "10080m"].includes(w.name) ||
            (a.provider === "codex" && a.plan?.toLowerCase() === "free" && w.name === "43200m"));
    QB.providerPace = (accounts, provider, history, now = QB.now()) => {
        const active = accounts.filter(a => a.provider === provider && a.user_state === "active");
        const samples = active.flatMap(a => {
            const windows = a.windows.filter(w => longWindow(a, w));
            const sample = windows.length === 1 && QB.windowPace(a, windows[0], history, now);
            return sample ? [sample] : [];
        });
        return {total:active.length, measured:samples.length,
            rate:samples.length ? samples.reduce((sum, sample) => sum + sample.rate / 100, 0) : null,
            expires:Math.min(...samples.map(sample => sample.expires))};
    };
    const ppPerHour = rate => t(`시간당 ${some(rate)}%p`, `${some(rate)} pp/h`);
    const unavailable = () => t("측정값 없음", "Unavailable");
    const spanLabel = ms => t(`최근 ${fmt.span(ms)} 관측`, `Last ${fmt.span(ms)} observed`);
    QB.windowPaceLabel = sample => {
        if (sample) refreshPaceAt(sample.expires);
        const basis = sample ? spanLabel(sample.span) : unavailable();
        return h("small.acct-pace", {title:basis}, sample ? ppPerHour(sample.rate) : "—",
            h("span.sr", null, " · ", basis));
    };
    QB.accountPace = (a, history) => {
        const windows = a.windows.filter(w => w.scope === "account");
        const now = QB.now();
        return h("div.usage-pace.account-pace", null, h("span", null, t("사용 속도", "Usage rate")),
            windows.length ? windows.map(w => {
                const sample = QB.windowPace(a, w, history, now);
                if (sample) refreshPaceAt(sample.expires);
                return h("span.pace-reading", null, W.window(w), " ",
                    sample ? [h("b", null, ppPerHour(sample.rate)), h("small", null, spanLabel(sample.span))] : unavailable());
            }) : h("small", null, unavailable()));
    };
    const providerPaceIndicator = (p, history) => {
        const {rate, total, measured, expires} = QB.providerPace(QB.state.accounts, p.provider, history);
        if (!total) return null;
        refreshPaceAt(expires);
        const value = rate > 0 && rate < .001 ? "<0.001" : new Intl.NumberFormat(QB.locale(), {maximumFractionDigits:3}).format(rate);
        const basis = p.usage?.free_30_day ? (p.usage.weekly ? t("주간·30일 한도", "Weekly & 30-day limits")
            : t("30일 한도", "30-day limits")) : t("주간 한도", "Weekly limits");
        return h("div.usage-pace.provider-pace", null,
            h("span", null, measured && measured < total ? t("측정된 계정의 사용 속도", "Measured accounts’ rate")
                : t("전체 사용 속도", "Total usage rate")),
            rate === null ? h("b", null, unavailable())
                : h("b", null, t(`시간당 ${value}계정분`, `${value} account limits/h`)),
            h("small", null, basis, " · ", t(`켜진 계정 ${measured}/${total}개 측정`, `${measured}/${total} active accounts measured`)));
    };

    // 서로 다른 구독의 백분율로 작업량을 추정하지 않는다. 현재 작업 비중을 유지할 때 가능한
    // 공통 속도 배율은 각 창에서 목표 시각까지 쓸 수 있는 속도 배율 중 최솟값이다.
    QB.poolPace = (state, provider, now, history) => {
        const future = ms => Number.isFinite(ms) && ms > now ? ms : Infinity;
        const common = future(QB.sharedReset(state, provider));
        const target = a => {
            if (!a.quota_policy?.boost_expiry) return Math.min(common, future(a.quota_policy?.boost_until * 1000));
            return Math.min(common, future(QB.creditDeadline(a, now)));
        };
        const project = (w, a, deadline, reserveEnd) => {
            const sample = w.pace, reset = Date.parse(w.reset_at), at = Date.parse(w.observed_at);
            const reserve = QB.codexPace?.reserveFloor(a, w, state, now) ?? w.reserve_pct;
            const until = Math.min(reset, deadline, reserveEnd), duration = until - now;
            const left = w.remaining_pct, guard = a.credits?.guard ? 1 : 0;
            if (!sample || w.stale || !fresh(at, now) || !(duration > 0) || w.limited === "quota" ||
                !Number.isFinite(left) || left <= guard || left > 100 || !w.reserve_field ||
                !Number.isFinite(reserve) || reserve < 0 || reserve >= 100) return null;
            const asOf = Date.parse(sample.as_of);
            if (!(at <= asOf && asOf <= now)) return null;
            const measured = sample.recent_rate > 0 && recentRate(w, at, now);
            const hourly = !measured && Number.isFinite(common)
                ? historyRate(history, a.id, w, at, 1) ?? historyRate(history, a.id, w, at, 2) : null;
            const recent = !!measured || hourly !== null;
            const rate = measured ? measured.rate : hourly ?? sample.average_rate;
            if (!Number.isFinite(rate) || rate <= 0) return null;
            const uncertain = !measured || !!(sample.recent_changing || sample.truncated || a.outside_used);
            const spread = uncertain ? 2 : 1;
            const floor = Math.max(guard, reserve);
            const soft = floor > guard && !!a.quota_policy?.["soft_" + w.reserve_field];
            if (left <= floor && !soft) return null;
            // 1%p 반올림 오차와 관측 지연을 반영한다. 변동 시 절반과 두 배 속도에서도 비교한다.
            const earliest = Math.max(now, at + (left - floor - 1) * hour / (rate * spread));
            const low = (earliest - now) / duration;
            const late = amount => now + (amount + 1) * hour * spread / rate;
            const stop = late(left - (soft ? guard : floor));
            const kind = stop < until ? "fast" : soft && (left <= floor || late(left - floor) < until) ? "conditional"
                : low > 1 ? "room" : uncertain ? "unknown" : "near";
            return {kind, low, until, reset, stop, field:w.reserve_field, floor, soft, recent, uncertain, reserveEnd,
                earliest, latest:late(left - floor), available:Math.max(0, left - floor),
                protected:guard > reserve, rate, assigned:deadline < reset};
        };
        const assess = a => {
            const windows = a.windows.filter(w => w.scope === "account");
            const reserveEnd = future(QB.codexPace?.reserveUntil(a, state, now) * 1000);
            const unknown = {id:a.id, kind:"unknown", reserveEnd};
            if (!a.pool_eligible || !windows.length || new Set(windows.map(w => w.name)).size !== windows.length) return unknown;
            const deadline = target(a);
            const rows = windows.map(w => project(w, a, deadline, reserveEnd));
            if (rows.some(r => !r)) return unknown;
            const tight = rows.reduce((x,y) => x.low <= y.low ? x : y);
            const first = rows.reduce((x,y) => x.stop <= y.stop ? x : y);
            const risk = rows.filter(r => r.kind === "fast").sort((x,y) => x.stop - y.stop)[0];
            const main = risk || rows.find(r => r.kind === "conditional") || rows.find(r => r.kind === "unknown") || tight;
            // 먼저 초기화되더라도 소진되지 않는 창은 다른 창의 제한을 풀 수 없다.
            const blocking = rows.filter(r => r.low <= 1 && now + r.low * (r.until - now) <= first.stop);
            return {...main, id:a.id, plan:byReset(rows, common, now), low:tight.low, stop:first.stop,
                back:Math.min(...blocking.map(r => r.reset)), review:Math.min(...rows.map(r => r.until)),
                uncertain:rows.some(r => r.uncertain), average:rows.some(r => !r.recent)};
        };
        const all = state.accounts.filter(a => a.provider === provider);
        const usable = all.filter(a => a.user_state === "active" && !a.drain && a.pool_eligible !== false &&
            !a.credits?.in_use && ["ready","in_use"].includes(a.state));
        const results = usable.map(assess);
        const count = kind => results.filter(r => r.kind === kind).length;
        const fast = count("fast"), room = count("room"), unknown = count("unknown"), conditional = count("conditional");
        const n = results.length;
        // 막힌 계정이 다시 요청을 받을 수 있는 시각과 다음 재평가 시각을 구분한다.
        const back = state.providers?.find(p => p.provider === provider)?.earliest_back?.at;
        const held = all.filter(a => a.user_state === "active" && ["quota","reserve"].includes(a.state));
        const recovery = Math.min(future(Date.parse(back)), ...held.map(a => future(Date.parse(a.state_until))), ...results.map(x => x.back));
        const lastStop = Math.max(...results.map(x => x.stop));
        const overlap = n > 0 && fast === n && lastStop < recovery &&
            held.every(a => Date.parse(a.state_until) > now);
        const status = !n ? "off" : fast && room ? "balance" : fast ? (overlap ? "slow" : "watch")
            : unknown ? "partial" : conditional ? "conditional" : room === n ? "room" : "near";
        const scale = (status === "room" || status === "slow") && results.every(x => !x.uncertain)
            ? Math.min(...results.map(x => x.low)) : null;
        const reviewAt = Math.min(recovery, ...results.map(r => r.review ?? Infinity));
        return {status, scale, common, completion:completion(results,common), results, excluded:all.length-n, n, unknown, overlap, lastStop, recovery, reviewAt};
    };

    // 상태 스트림이 조용한 동안에도 만료 순간에는 과거 계획을 걷어 낸다.
    let clock;
    const countdown = at => {
        const ms = at - QB.now();
        return ms <= 0 ? t("예정 시각 지남", "Time passed") : ms < 60000 ? t("1분 미만 남음", "Under 1 min left")
            : t(`${fmt.span(ms)} 남음`, `${fmt.span(ms)} left`);
    };
    QB.resetCountdown = at => {
        let planMinute = Math.floor(QB.now() / 60000);
        if (!clock) clock = setTimeout(function tick() {
            clock = null;
            const nodes = [...document.querySelectorAll("[data-reset-clock]")];
            if (!nodes.length) return;
            let expired = false;
            for (const el of nodes) {
                const time = Number(el.dataset.resetClock);
                el.textContent = countdown(time);
                expired ||= time <= QB.now();
            }
            const minute = Math.floor(QB.now() / 60000);
            const recalculate = planMinute !== minute && document.querySelector(".reset-plan");
            planMinute = minute;
            clock = setTimeout(tick, 1000);
            if (expired || recalculate) QB.refresh();
        }, 1000);
        return h("b.reset-count", {"data-reset-clock":at}, countdown(at));
    };

    // 같은 계정이 마감, 회복, 사용량 순위에 반복돼도 갱신 뒤 원래 링크로 돌아간다.
    const accountLink = (id, key) => {
        const account = QB.accountLink(id);
        if (account.dataset.key) account.dataset.key = key + ":" + id;
        return account;
    };
    // 계정 요약에서 열었던 근거가 사용량 화면까지 밀어내지 않도록 화면별로 기억한다.
    const disclosure = (provider, key, title) => {
        const about = title + " · " + W.provider(provider);
        const [flip, detail] = QB.info(about, null, {id:`${QB.route.page}-${key}-${provider}`, block:true});
        flip.setAttribute("aria-label", about);
        flip.title = about;
        return [flip, detail];
    };
    // 눈금 끝이 이 계정의 필요 속도다. 주간 잔량을 그리는 막대와 모양을 구별한다.
    const targetDial = r => {
        const progress = r.rate / r.needed;
        const angle = 180 * progress;
        const percentage = progress < .01 ? "<1" : Math.floor(progress * 100);
        const text = t(`필요 속도의 ${percentage}%로 사용 중`, `At ${percentage}% of required pace`);
        const arc = "M3 16a13 13 0 0 1 26 0";
        return s("svg", {class:"target-dial", viewBox:"0 0 32 20", role:"img", "aria-label":text},
            s("title", null, text), s("path", {d:arc, class:"track"}),
            s("path", {d:arc, pathLength:100, "stroke-dasharray":`${progress * 100} 100`}),
            s("path", {d:"M16 16H7", transform:`rotate(${angle} 16 16)`, class:"needle"}),
            s("circle", {cx:16, cy:16, r:2.2}));
    };

    const resetIndicator = (provider, a) => {
        const heading = t("공통 초기화 예정", "Planned reset");
        const when = time => fmt.whenLong(new Date(time).toISOString());
        const at = a.common;
        const label = W.provider(provider) + " · " + heading;
        const date = Number.isFinite(at) ? t(`공통 일정 ${when(at)}`, `Planned reset ${when(at)}`) : t("공통 일정 설정","Set planned reset");
        const link = h("button.link.reset-edit", {type:"button", "data-key":"deadline:"+provider,
            "aria-label":date + " · " + W.provider(provider) + (Number.isFinite(at) ? t(" 일정 변경"," · Edit") : ""),
            title:t("예정 시각 설정","Set planned reset"),
            onclick:async () => {
                await QB.go({page:"settings",section:"placement"});
                document.querySelector(`[data-key="set:${provider}_reset_at"]`)?.focus();
            }}, icon("calendar"), h("span", null, date), icon("right"));
        if (!Number.isFinite(at)) return Number.isSafeInteger(QB.state.settings[provider+"_reset_at"]) ? link : null;
        const c = a.completion;
        const rows = a.results.map(r => ({id:r.id, reserveEnd:r.reserveEnd, ...r.plan}));
        const count = kind => rows.filter(r => r.kind === kind).length;
        const behind = count("behind"), limited = rows.filter(r => r.kind === "limited" && !r.acceleratingOnly).length;
        const nearRisk = rows.filter(r => r.kind === "limited" && r.acceleratingOnly).length;
        const both = rows.filter(r => r.kind === "behind" && r.limitedUntil && !r.acceleratingOnly).length;
        const acceleration = rows.filter(r => r.kind === "behind" && r.acceleratingOnly).length;
        const uncertain = rows.filter(r => !r.kind || r.kind === "uncertain").length;
        const summary = c.kind === "off" ? t("현재 배정 가능한 구독 없음","No eligible subscriptions")
            : c.kind === "met" ? t("모두 남겨 둘 양에 도달","All reserves reached")
            : c.kind === "enough" ? t("마감 전 모두 소진 예상","All on track by the deadline")
            : [behind && (t(`잔량 예상 ${behind}개 계정`, `${QB.count(behind,"account")} behind`) +
                (both ? t(` (이 중 5시간 제약 ${both}개)`, ` (${both} also limited by 5h)`) : "")),
                acceleration && t(`이 중 ${acceleration}개는 가속 시 5시간 한도 주의`, `Of these, ${acceleration} may hit the 5h limit if sped up`),
                nearRisk && t(`가속 시 5시간 한도 주의 ${nearRisk}개`, `${nearRisk} may hit the 5h limit if sped up`),
                limited && t(`5시간 제약 ${limited}개`, `${limited} limited by 5h`),
                uncertain && t(`미확정 ${uncertain}개`, `${uncertain} uncertain`)].filter(Boolean).join(" · ");
        const number = v => v >= 1000 ? short(v) : some(v);
        const multiplier = f => {
            if (!(f > 0)) return null;
            if (f > 1 && f < 1.005) return t("현재보다 0.5% 미만 더 필요","Less than 0.5% faster needed");
            if (f < .1) return t("필요 속도는 현재의 0.1배 미만","Under 0.1× current pace needed");
            const ratio = f > 1 && one(f) === 1 ? f.toFixed(2) : number(f);
            return [t("현재의 약 ", "Needs ≈ "), h("strong", null, t(`${ratio}배`, `${ratio}×`)), t(" 필요", " current pace")];
        };
        const eta = (time, all) => {
            if (!Number.isFinite(time)) return null;
            const date = when(time);
            if (time > at) return all ? t(`공통 초기화가 없다면 현 속도로 ${date}쯤 모두 소진`, `Without a shared reset, all used up around ${date} at this pace`)
                : t(`초기화가 없다면 ${date}쯤 소진`, `Without a reset, used up around ${date}`);
            return all ? t(`현재 속도면 ${date}쯤 모두 소진`, `At this pace, all used up around ${date}`)
                : t(`현 속도면 ${date}쯤 소진`, `At this pace, used up around ${date}`);
        };
        // 먼저 끝나는 회차가 있으면 가장 큰 배율이 필요한 계정과 마지막 소진 계정이 다를 수 있다.
        const leftover = n => t(`남겨 둘 양을 뺀 예상 잔량 ${number(n)}%p`, `${number(n)} pp above reserve at the deadline`);
        const peak = c.factor > 1 && rows.find(r => r.id === c.id);
        const tied = peak ? rows.filter(r => r.id !== peak.id && r.factor > 1 && Math.abs(r.factor - peak.factor) < 1e-8).length : 0;
        const reserveEnds = time => t(`${when(time)} 예약분 사용 종료`, `Reserve use ends ${when(time)}`);
        const earlierEnd = r => r.until === r.reserveEnd ? reserveEnds(r.until)
            : t(`${when(r.until)} 회차 종료`, `Window ends ${when(r.until)}`);
        // 속도 측정값이 부족하거나 목표에 이미 도달해도 예약분 허용 시각은 확정돼 있다.
        const firstEnd = Math.min(...rows.map(r => r.reserveEnd));
        const peakNote = peak && peak.until < at ? earlierEnd(peak)
            : firstEnd < at && (rows.every(r => r.reserveEnd === firstEnd) ? reserveEnds(firstEnd)
                : t(`예약분 사용이 가장 먼저 끝나는 시각 ${when(firstEnd)}`, `Earliest end of reserve use ${when(firstEnd)}`));
        const scope = [c.incomplete && t("일부 미측정","Partial data"), c.approximate && t("추정","Estimate")].filter(Boolean).join(" · ");
        const action = rows.length ? t("계정별 속도","Pace by account") : t("계산 기준","How it works");
        const [flip, detail] = disclosure(provider, "reset-detail", action);
        flip.replaceChildren(action, icon("down"));
        if (rows.length) detail.append(h("p.muted", null, rows.some(r => Number.isFinite(r.reserveEnd))
            ? t("현재 배정 기준 · 조절 중인 계정은 허용된 예약분 포함","Current workload split · Includes reserves where allowed by speed control")
            : t("현재 배정 기준 · 남겨 둘 양 제외","Current workload split · Reserves excluded")));
        if (Number.isFinite(c.eta)) detail.append(h("p.reset-eta", null, icon("clock"), eta(c.eta, true)));
        for (const r of rows) {
            const account = accountLink(r.id, "reset-plan");
            if (!r.field) {
                detail.append(h("span.pace-item", null, h("span.pace-head", null, account, t("측정값 부족","Insufficient data")),
                    r.reserveEnd < at && h("small.muted", null, reserveEnds(r.reserveEnd))));
                continue;
            }
            const basis = r.recent ? t("최근","Recent") : t("회차 평균","Window average");
            const speed = h("span.reset-rates", null,
                h("span", null, basis, " ", h("b", null, number(r.rate)), t("%p/시간"," pp/h")),
                h("span", null, t("필요 ","Need "), h("b", null, number(r.needed)), t("%p/시간"," pp/h")));
            const status = r.kind === "met" ? t("목표 도달","Reserve reached") : r.acceleratingOnly
                ? t("가속 시 5시간 한도 주의","5h limit at higher pace") : r.limitedUntil
                ? t("5시간 제약","5h constraint") : r.factor > 1 ? multiplier(r.factor)
                : r.kind === "enough" ? t("현재 속도면 충분","On track") : t("소진 미확정","Uncertain");
            const floor = r.protected ? t("크레딧 보호","Credit guard") : r.soft ? t("유연","Flexible") : t("고정","Fixed");
            const meta = [W.window(r.field), Number.isFinite(r.reserveEnd) && t("예약분 포함","Reserves included"),
                (r.floor > 0 || !Number.isFinite(r.reserveEnd)) && floor+" "+r.floor+"%", r.until < at && earlierEnd(r),
                r.uncertain && t("추정","estimate")].filter(Boolean).join(" · ");
            const outcome = [r.kind === "uncertain" && r.factor > 1 && t("마감 전 소진 불확실","May miss the deadline"),
                r.kind === "behind" && r.limitedUntil && t("잔량 예상","Behind"),
                r.remaining > 0 && r.kind !== "uncertain" && leftover(r.remaining),
                r.kind !== "met" && eta(r.eta, false),
                r.limitedUntil && (r.flexible ? t("유연 5시간 한도","Flexible 5h reserve") : t("5시간 한도","5h limit")),
                r.limitedUntil && t(`${when(r.limitedUntil)} 초기화`, `Resets ${when(r.limitedUntil)}`)].filter(Boolean).join(" · ");
            detail.append(h("span.pace-item", null,
                h("span.pace-head", null, account, h("b", {class:r.kind}, status)),
                speed,
                r.needed > 0 && r.kind !== "uncertain" && h("span.reset-bars", {"aria-hidden":"true"},
                    h("i", {class:r.kind, vars:{"--progress":Math.min(100, 100*r.rate/r.needed)+"%"}})),
                outcome && h("small", null, outcome), h("small.muted", null, meta)));
        }
        const basis = [
            (limited || both || acceleration || nearRisk) && t("현재 속도나 필요 속도에서 5시간 한도에 먼저 닿을 수 있습니다.", "The 5h limit may interrupt work at the current or required pace."),
            rows.some(r => r.needed > 0 && r.kind !== "uncertain") && t("막대가 차면 필요한 속도에 도달한 것입니다.", "A full bar means the required pace is met."),
            a.excluded ? t(`유료 크레딧과 배정 대상이 아닌 계정 ${a.excluded}개는 제외했습니다.`, `Excludes paid credits and ${QB.count(a.excluded,"ineligible account")}.`)
                : t("유료 크레딧은 제외합니다.", "Excludes paid credits."),
            t("공통 일정은 초기화를 보장하지 않으며 리셋권을 쓰지 않습니다.", "A planned reset is not guaranteed and never spends a reset credit.")
        ].filter(Boolean).join(" ");
        if (rows.length) detail.append(h("details.reset-note", {"data-key":"basis:"+provider},
            h("summary", {"data-key":"basis-open:"+provider}, t("계산 기준","How it works")), basis));
        else detail.append(basis);
        return h("div.reset-plan", {role:"group", "aria-label":label},
            h("div.pace-head.reset-date", null, link, QB.resetCountdown(at)),
            h("div.pace-head.reset-outcome", null, h("b", {class:c.kind}, summary), scope && h("small", null, scope)),
            peak && h("div.reset-peak", null,
                h("span.peak-accounts", null, accountLink(c.id, "reset-peak"),
                    tied > 0 && h("span", null, t(`외 ${tied}개 계정`, `+ ${QB.count(tied,"other account")}`))),
                h("span.reset-factor", null, peak.kind !== "uncertain" && targetDial(peak), h("b", null, multiplier(c.factor)))),
            peakNote && h("small.reset-earlier", null, peakNote),
            flip, detail);
    };

    QB.paceIndicator = (p, history) => {
        const a = QB.poolPace(QB.state, p.provider, QB.now(), history);
        for (const r of a.results) if (Number.isFinite(r.reserveEnd)) QB.codexPace?.watch(r.reserveEnd / 1000);
        const plan = resetIndicator(p.provider, a);
        if (!a.n || !Number.isFinite(a.common)) return {guide:plan};
        const labels = {
            room:t("여유","Room left"), fast:t("조기 도달 예상","At risk"),
            near:t("목표 근처","On pace"), conditional:t("유연 한도 도달 예상","May reach flexible reserve"),
            unknown:t("판단 보류","Uncertain")
        };
        const titles = {...labels, room:t("목표까지 여유","Room until target"), balance:t("계정 간 배정 확인","Check workload split"),
            partial:a.unknown === a.n ? t("속도 판단 보류","Uncertain pace") : t("일부만 예측 가능","Partial estimate"),
            slow:t("모두 중단될 수 있음","All may pause"), watch:t("소진 순서 확인","Check timing")};
        const heading = t("작업 연속성", "Continuity");
        const when = time => fmt.whenLong(new Date(time).toISOString());
        const note = [
            t("현재 배정 비율을 유지할 때 5시간과 주간 중 더 빠듯한 한도를 기준으로 봅니다.", "At the current workload split, each limit is checked up to its reset or an earlier target."),
            t("배정 목표가 더 이르면 그때까지만 계산합니다. 현재 적용 중인 유연 한도 아래의 잔량과 유료 크레딧은 여유에서 뺍니다.", "A target does not guarantee a reset. Headroom excludes active flexible reserves and paid credits."),
            a.results.some(r => r.uncertain) && t("평균을 쓰거나 속도가 불안정하면 절반과 두 배 속도에서도 같은 판단일 때만 방향을 표시합니다.", "When using averages or unstable readings, the direction must hold at both half and double the estimated pace."),
            a.excluded && t(`판단에서 제외한 계정 ${a.excluded}개.`, `Excluded accounts: ${a.excluded}.`)
        ].filter(Boolean).join(" ");
        const [flip, detail] = disclosure(p.provider, "continuity", heading);
        for (const r of a.results) {
            const floor = r.protected ? t("크레딧 보호 1%", "Credit guard 1%") : r.floor && t(`${r.soft ? "유연" : "고정"} ${r.floor}%`, `${r.soft ? "Flexible" : "Fixed"} ${r.floor}%`);
            const limit = r.field && [r.field, floor, r.until === r.reserveEnd ? t("예약분 사용 종료","Reserve use ends")
                : r.assigned ? t("배정 목표","Target") : t("초기화","Reset"), when(r.until)].filter(Boolean).join(" · ");
            const speed = r.rate && t(`${r.recent ? "최근" : "평균"} 시간당 ${some(r.rate)}%p`, `${r.recent ? "Recent" : "Average"} ${some(r.rate)} pp/h`);
            detail.append(h("div.pace-item", null,
                h("div.pace-head", null, accountLink(r.id, "pace:to"), h("span.pace-kind", {class:r.kind}, labels[r.kind])),
                h("small", null, [speed, limit].filter(Boolean).join(" · "))));
        }
        detail.append(h("details.reset-note", {"data-key":"pace-basis:"+p.provider},
            h("summary", {"data-key":"pace-basis-open:"+p.provider}, t("계산 기준","How it works")), note));
        const reason = a.overlap ? t(`${when(a.lastStop)}까지 모두 한도에 닿을 수 있습니다.`, `All may hit a limit by ${when(a.lastStop)}.`)
            : a.status === "room" ? t(`현재 배정 비율 기준 · ${when(a.reviewAt)}까지`, `Same workload split · until ${when(a.reviewAt)}`)
            : a.results.some(r => r.average) ? t("일부 한도는 회차 평균 기준", "Includes averages since reset") : null;
        const status = a.status === "room" ? t("한도에 여유","Room left") : titles[a.status];
        if (reason) detail.prepend(h("p", null, reason));
        flip.classList.add("pace-head");
        flip.setAttribute("aria-label", `${status} · ${heading} · ${W.provider(p.provider)}`);
        flip.replaceChildren(icon("activity"), h("b", {class:a.status}, status), icon("down","caret"));
        return {guide:plan, quiet:["room","near"].includes(a.status), continuity:h("div.pool-pace.scheduled", null,
            flip, detail)};
    };

    // The three sentences about a provider's total, the same here and in the summary.
    QB.totalLeft = u => u.left === null ? t("남은 양 확인 전","Amount left not known yet") : some(u.left) === "<0.1" ? t(`계정 ${u.total}개의 한도 중 0.1개 미만 남음`, `Less than 0.1 of ${u.total} accounts’ limits left`) : t(`계정 ${u.total}개의 한도 중 ${one(u.left)}개만큼 남음`, `${one(u.left)} of ${u.total} accounts’ limits left`);
    QB.totalPace = u => u.gap === null ? t("고르게 쓸 때와 비교할 값이 아직 없습니다","Nothing to compare with even use yet") : Math.abs(u.gap) < .1 ? t("고르게 쓰는 속도와 비슷합니다", "About even use") : u.gap > 0 ? t(`고르게 쓸 때보다 ${one(u.gap)}개만큼 더 남았습니다`, `${one(u.gap)} more than even use would leave`) : t(`고르게 쓸 때보다 ${one(-u.gap)}개만큼 모자랍니다`, `${one(-u.gap)} less than even use would leave`);
    QB.totalScope = u => { const x = u.excluded; return [t(`측정 ${u.measured}/${u.total}`, `Measured ${u.measured}/${u.total}`), x.paused && t(`일시정지 ${x.paused}개 제외`, `${x.paused} paused left out`), x.off && t(`꺼짐 ${x.off}개 제외`, `${x.off} off left out`), x.other && t(`확인 불가 ${x.other}개 제외`, `${x.other} unknown left out`)].filter(Boolean).join(" · "); };
    const one = n => Math.round(n * 10) / 10;
    const some = n => n > 0 && one(n) === 0 ? "<0.1" : String(one(n)); // a little left must not read as none
    const providerStatus = p => {
        const count = Number.isSafeInteger(p.usable) ? `${p.usable}/${p.total} ` : "";
        const verdict = p.verdict === "available" && !count ? "unknown" : p.verdict;
        const [text, tone, glyph] = ({
            available:[count + t("사용 가능","available"),"ready","check"],
            unavailable:[t("사용 불가","Unavailable"),"blocked","ban"],
            credits:[count + t("유료 크레딧만 가능","paid credits only"),"paid","coins"],
            none:[t("계정 없음","No accounts"),"inactive","users"],
            off:[t("꺼짐","Off"),"inactive","power"]
        })[verdict] || [t("확인 전","Not checked"),"inactive","hourglass"];
        return h("span.provider-status", {class:tone}, icon(glyph), text);
    };
    // 가용 수는 코어 판정, 잔량은 한도를 1로 본 합계다. 두 분모가 다를 수 있다.
    const providerFacts = (p, first, usage, quietPace) => {
        const u = p.usage;
        const paid = QB.state.accounts.filter(a => a.provider === p.provider && a.user_state === "active" &&
            (a.state === "credits" || a.credits?.in_use));
        const critical = p.verdict === "unavailable" || p.verdict === "credits";
        const when = (event, key, glyph, label) => event && h("div.step", null,
            icon(glyph), h("span.muted", null, label), h("b", null, fmt.whenLong(event.at)),
            event.account && accountLink(event.account, key));
        const recovery = when(p.earliest_back, "recovery", "refresh", t("먼저 회복","Back first"));
        const stop = when(first, "first-stop", "clock", t("먼저 멈춤","Stops first"));
        const active = paid.map(a => accountLink(a.id, "paid"));
        const [flip, detail] = disclosure(p.provider, "limits", t("한도 상세","Limit details"));
        if (p.detail && !(critical && !recovery)) detail.append(h("p", null, p.detail));
        if (u) {
            detail.append(h("p", null, QB.totalLeft(u), ". ", QB.totalPace(u), "."),
                h("p", null, t("요금제 크기와 관계없이 계정 하나를 1로 셉니다.", "Every account counts as 1, whatever its plan.")),
                h("p", null, QB.totalScope(u)));
        }
        if (recovery && !critical) detail.append(recovery);
        if (paid.length > 1) detail.append(h("div.paid-list", null, icon("coins"), active));
        if (quietPace) detail.append(quietPace);
        const label = u?.free_30_day ? u.weekly ? t("주간·30일 잔량","Weekly & 30-day left") : t("30일 잔량","30-day left")
            : t("주간 잔량","Weekly left");
        const left = u?.left === null ? t("확인 전","Unknown") : u && t(`${some(u.left)} / ${u.total}개 계정`, `${some(u.left)} / ${QB.count(u.total,"account")}`);
        const figure = u && u.total ? [label, h("b", null, left)] : [t("한도 상세","Limit details")];
        flip.replaceChildren(...figure, icon("down","caret"));
        flip.removeAttribute("aria-label");
        flip.append(h("span.sr", null, " · ", W.provider(p.provider)));
        const incomplete = u && [u.excluded?.other && t(`미확인 ${u.excluded.other}개`, `${u.excluded.other} unknown`),
            u.truncated && t("일부 기록","Partial history")].filter(Boolean).join(" · ");
        return [
            paid.length > 0 && h("p.provider-paid", null, icon("coins"), t("유료 크레딧 사용 중","Using paid credits"),
                paid.length === 1 ? active[0] : t(`${paid.length}개 계정`, QB.count(paid.length,"account"))),
            critical && (recovery || (p.detail && h("p", null, p.detail))),
            detail.childElementCount > 0 && [h("div.total", null, flip, incomplete && h("small.partial", null, icon("hourglass"), incomplete),
                usage && u && u.gap !== null && h("small.muted", null, Math.abs(u.gap) < .1 ? t("고른 속도","Even pace")
                    : u.gap > 0 ? t(`고르게 쓸 때보다 ${one(u.gap)} 많음`, `${one(u.gap)} above even use`)
                    : t(`고르게 쓸 때보다 ${one(-u.gap)} 적음`, `${one(-u.gap)} below even use`))),
                !usage && u && u.total > 0 && u.left !== null &&
                    h("div.bar.ok", {role:"img", "aria-label":`${QB.totalLeft(u)}. ${QB.totalPace(u)}`},
                        h("i.fill", {vars:{"--v":`${u.left / u.total * 100}%`}}),
                        u.gap !== null && h("i.tick.pace", {vars:{"--v":`${(u.left - u.gap) / u.total * 100}%`}})),
                detail],
            stop
        ];
    };

    QB.providerOverview = (p, history, {first, usage = false, plot, table} = {}) => {
        const {guide, continuity, quiet} = QB.paceIndicator(p, history);
        const head = h("header.provider-head", null,
            h("h2", null, QB.providerMark(p.provider), h("span", {"aria-hidden":"true"}, W.provider(p.provider))),
            providerStatus(p), table);
        return [
            h("div.provider-now", null, head, providerPaceIndicator(p, history),
                providerFacts(p, first, usage, quiet && continuity), !quiet && !usage && continuity),
            plot,
            h("div.provider-guide", null, guide, p.provider === "codex" && QB.codexPace.link(), !quiet && usage && continuity)
        ];
    };

    // 12,400 → 1.2만 / 12K. Exact numbers are in the table behind each chart.
    const short = n => new Intl.NumberFormat(QB.locale(), {notation:"compact", maximumFractionDigits:n < 1e8 && QB.lang === "ko" && n >= 1e5 ? 0 : 1}).format(n);
    const gapPreference = "qb.usage.gap-style";
    const readGapStyle = () => {
        try { if (localStorage.getItem(gapPreference) === "step") return "step"; } catch { /* 저장소 없이도 그린다. */ }
        return "linear";
    };
    const view = QB.usageView = {metric:"tokens", range:"24h", by:"account", hidden:new Set(), gapStyle:readGapStyle()};
    const gapLabel = () => t("관측 공백","Observation gap");
    const gapControl = () => h("label.select.gap-control", null, h("i.lg.gap-key", {"aria-hidden":"true"}), h("span", null, gapLabel()),
        h("select", {"data-key":"usage-gap-style", "data-live":"", title:t("계정과 공급자 그래프에 적용","Applies to account and provider charts"), onchange:e => {
            view.gapStyle = e.currentTarget.value;
            try { localStorage.setItem(gapPreference, view.gapStyle); } catch { /* 이 화면의 선택은 유지한다. */ }
            QB.redraw();
        }}, h("option", {value:"linear", selected:view.gapStyle === "linear"}, t("완만하게 연결","Sloped")),
        h("option", {value:"step", selected:view.gapStyle === "step"}, t("다음 관측에서 변경","Step at next reading"))));

    /* ---------- lines: what is left ---------- */
    const day = d => `${d.getMonth() + 1}/${d.getDate()}`;
    // 활성 계정의 5분 확인 간격과 지연을 감안해 12분을 넘는 기간을 공백으로 표시한다.
    const gapAfter = 12 * 60 * 1000;
    const chartHistory = ({points, resets = [], observationGaps}) => {
        const edges = resets.map(Date.parse).sort((a,b) => a-b);
        const explicit = new Map((observationGaps || []).map(([from, to]) => [Date.parse(from), Date.parse(to)]));
        const runs = [], bridges = [];
        const readings = points.map(([at, value]) => [Date.parse(at), value]);
        const values = new Map(readings);
        let run = [], boundary = 0;
        const split = () => { if (run.length) runs.push(run); run = []; };
        for (let i = 0; i < readings.length; i++) {
            const point = readings[i], [at, value] = point;
            let reset = false;
            while (edges[boundary] <= at) { boundary++; reset = true; }
            if (reset || value === null) split();
            if (value === null) continue;
            if (observationGaps === undefined && run.length && at - run.at(-1)[0] > gapAfter) {
                bridges.push([run.at(-1), point]);
                split();
            }
            run.push(point);
            const end = explicit.get(at);
            if (!(end > at) || readings[i + 1]?.[0] === at || edges[boundary] <= end) continue;
            // 공급자 그래프에는 현재 시각 등 관측값에서 유도한 중간 점도 들어간다.
            let j = i + 1;
            while (j < readings.length && readings[j][0] < end && readings[j][1] !== null) j++;
            if (readings[j]?.[0] !== end || readings[j][1] === null) continue;
            // 다음 관측 시각에 유도값과 새 관측값이 함께 있으면 새 관측값에 잇는다.
            while (readings[j + 1]?.[0] === end && readings[j + 1][1] !== null) j++;
            if (readings[j + 1]?.[0] === end) continue;
            bridges.push([point, readings[j]]);
            for (let k = i + 1; readings[k][0] < end; k++) values.delete(readings[k][0]);
            split();
            i = j - 1;
        }
        split();
        return {runs, bridges, values};
    };
    const readingAt = ({runs, values}, at) => {
        if (values.has(at)) return values.get(at);
        const run = runs.findLast(r => at >= r[0][0] && at <= r.at(-1)[0]);
        if (!run) return null;
        return run.reduce((a,b) => Math.abs(b[0] - at) <= Math.abs(a[0] - at) ? b : a)[1];
    };
    const lineChart = ({named = true, W:wide, H:height, from, to, top, unit, series, steady, spans = [], unseen, resets = [], label}) => {
        const width = innerWidth < 640 ? 400 : wide; // the drawing scales with the window; a phone gets fewer units so its text stays readable
        const M = {l:34, r:8, t:16, b:20};
        const x = iso => M.l + (new Date(iso) - from) / (to - from) * (width - M.l - M.r);
        const y = v => M.t + (1 - v / top) * (height - M.t - M.b);
        const floor = height - M.b;
        const now = QB.now();
        const path = points => { let pen = "M"; return points.map(([at, v]) => { if (v === null) { pen = "M"; return ""; } const part = `${pen}${x(at).toFixed(1)} ${y(v).toFixed(1)}`; pen = "L"; return part; }).join(""); };
        const wash = runs => runs.filter(r => r.length > 1).map(r => `${path(r)}L${x(r.at(-1)[0]).toFixed(1)} ${floor}L${x(r[0][0]).toFixed(1)} ${floor}Z`).join("");
        const lines = series.map(l => ({...l, ...chartHistory(l)}));
        const bridge = ([a, b]) => path(view.gapStyle === "step" ? [a, [b[0], a[1]], b] : [a, b]);
        const hours = []; const tick = new Date(from); tick.setMinutes(0, 0, 0); tick.setHours(Math.ceil((tick.getHours() + 1) / 6) * 6);
        for (; +tick < to; tick.setHours(tick.getHours() + 6)) if (Math.abs(x(tick) - x(now)) > 34) hours.push(s("text", {x:x(tick), y:height - 4, class:tick.getHours() ? "axis mid" : "axis mid strong"}, tick.getHours() ? fmt.time(tick) : day(tick)));
        // The number stands at the end of its line; two close ones are pushed apart.
        const ends = lines.filter(l => l.runs.length).map(l => {
            const [at, v] = l.runs.at(-1).at(-1);
            return {l, at, v, y:y(v) + 4};
        }).sort((a, b) => b.v - a.v);
        for (let i = 1; i < ends.length; i++) if (ends[i].y - ends[i - 1].y < 14) { const mid = (ends[i].y + ends[i - 1].y) / 2; ends[i - 1].y = mid - 7; ends[i].y = mid + 7; }
        const svg = s("svg", {viewBox:`0 0 ${width} ${height}`, class:"chart", role:"img", "aria-label":label},
            s("rect", {x:x(now), y:M.t, width:width - M.r - x(now), height:floor - M.t, class:"future"}),
            spans.map(([a, b]) => s("rect", {x:x(a), y:M.t, width:Math.max(2, x(b) - x(a)), height:floor - M.t, class:"credit"})),
            unseen && +new Date(unseen) < now && [s("defs", null, s("pattern", {id:"unseen", width:6, height:6, patternUnits:"userSpaceOnUse", patternTransform:"rotate(45)"}, s("line", {x1:0, y1:0, x2:0, y2:6, class:"hatch"}))),
                s("rect", {x:Math.max(M.l, x(unseen)), y:M.t, width:x(now) - Math.max(M.l, x(unseen)), height:floor - M.t, fill:"url(#unseen)"})],
            [0, top / 2, top].map(v => [s("line", {x1:M.l, x2:width - M.r, y1:y(v), y2:y(v), class:v ? "grid" : "grid base"}), s("text", {x:M.l - 6, y:y(v) + 4, class:"axis end"}, unit(v))]), hours,
            s("text", {x:x(now), y:height - 4, class:"axis mid strong"}, t("지금","Now")),
            lines.filter(l => l.wash).map(l => s("path", {d:wash(l.runs), class:`wash ${l.cls}`})),
            resets.filter(r => new Date(r.at) > from && new Date(r.at) <= to).map(r => s("path", {d:`M${x(r.at)} ${M.t - 9}l5 0l-5 8l-5 -8z`, class:`resetmark ${r.cls}`}, s("title", null, t(`${r.name} 초기화 ${fmt.whenLong(r.at)}`, `${r.name} reset ${fmt.whenLong(r.at)}`)))),
            steady && s("path", {d:path(steady), class:"line steady"}),
            series.map(l => l.forecast && s("path", {d:path(l.forecast), class:`line guess ${l.cls}`})),
            lines.map(l => [
                l.bridges.length > 0 && s("path", {d:l.bridges.map(bridge).join(""), class:`line gap ${l.cls}`}),
                s("path", {d:l.runs.map(path).join(""), class:`line ${l.cls}`}),
                l.runs.slice(0, -1).filter(r => r.length === 1).map(([[at,v]]) =>
                    s("circle", {cx:x(at), cy:y(v), r:2.5, class:`dotend ${l.cls}`}))
            ]),
            ends.map(e => [s("circle", {cx:x(e.at), cy:y(e.v), r:4, class:`dotend ${e.l.cls}`}), named && s("text", {x:x(e.at) + 9, y:e.y - 5, class:"axis strong halo"}, unit(e.v))]));
        const cross = h("i.cross", {"aria-hidden":"true"});
        const tip = h("div.tipbox", {"aria-hidden":"true", hidden:true});
        const plot = h("div.plot", {onpointerleave:() => { tip.hidden = true; cross.hidden = true; }, onpointermove:e => {
            const box = plot.getBoundingClientRect();
            const at = +from + ((e.clientX - box.left) / box.width * width - M.l) / (width - M.l - M.r) * (to - from);
            const off = at < from || at > now || !ends.length;
            tip.hidden = cross.hidden = off;
            if (off) return;
            place(plot, tip, e.clientX - box.left); cross.style.setProperty("--x", `${e.clientX - box.left}px`);
            tip.replaceChildren(h("b", null, fmt.when(at)), ...lines.filter(l => l.runs.length).map(l => {
                const v = readingAt(l, at);
                return h("span", null, h("i.sw", {class:l.cls}), l.name, h("b", null, v === null ? t("관측 없음","No reading") : unit(v)));
            }));
        }}, svg, cross, tip);
        cross.hidden = true;
        return plot;
    };
    const place = (plot, tip, at) => { tip.style.setProperty("--x", `${at}px`); tip.classList.toggle("left", at > plot.clientWidth / 2); };
    const body = rows => h("tbody", null, rows.map(r => h("tr", null, r.map(x => h("td", null, x)))));
    // Long lists are filled in when they are opened.
    const table = (caption, head, rows, id = caption) => {
        const label = t("숫자로 보기","Show numbers");
        const out = h("details.numbers", {"data-key":`num:${id}`},
            h("summary", {"data-key":`num-open:${id}`, "aria-label":`${label} · ${caption}`},
                QB.icon("table"), h("span.number-hint", {"aria-hidden":"true"}, label)),
            h("div.scroll", null, h("table", null, h("caption.sr", null, caption), h("thead", null, h("tr", null, head.map(x => h("th", null, x)))), body(typeof rows === "function" ? [] : rows))));
        if (typeof rows === "function") out.addEventListener("toggle", () => { if (out.open) out.querySelector("tbody").replaceWith(body(rows())); });
        return out;
    };
    const numbers = (caption, lines, unit, id) => table(caption, [t("시각","Time"), ...lines.map(l => l.name)], () => {
        // 각 열에 그 시각의 값만 표시한다. 공급자 공백 안에 들어간 유도값도 뺀다.
        const values = lines.map(l => chartHistory(l).values);
        return [...new Set(values.flatMap(v => [...v.keys()]))].sort((a, b) => b - a)
            .map(at => [fmt.when(at), ...values.map(v => v.get(at) == null ? "—" : unit(v.get(at)))]);
    }, id);
    const providerChart = (p, span, history) => {
        const u = p.usage;
        const name = W.provider(p.provider);
        const options = {usage:true};
        if (u && span && u.total > 0) {
            const lines = [{name:t("남은 양","left"), points:u.points, cls:p.provider, wash:true, observationGaps:u.observation_gaps || []}];
            options.table = numbers(name, lines, some, "provider:"+p.provider);
            options.plot = lineChart({W:560, H:174, ...span, top:u.total, unit:some, series:lines, steady:u.pace,
                label:`${name}: ${QB.totalLeft(u)}. ${QB.totalPace(u)}`});
        } else if (span) {
            options.plot = h("p.chart-empty", null, icon("chart"), p.total && !u
                ? t("잔량 추이 확인 불가","Remaining usage history unavailable")
                : t("잔량을 집계할 계정 없음","No accounts to chart"));
        }
        return h("article.chartbox.provider-chart", null, QB.providerOverview(p, history, options));
    };
    const accountChart = (a, data, span, history) => {
        // Its two numbers are in the heading already.
        const lines = QB.mainWindows(a).map((w, i) => w && ({w, cls:i ? "week" : "five", wash:!i, ...(data.windows.find(x => x.name === w.name) || {points:[]}), name:W.window(w), ...(a.login.ok ? {} : {forecast:null})})).filter(Boolean);
        const unit = v => `${Math.round(v)}%`;
        const has = lines.some(l => l.points.some(p => p[1] !== null));
        const seen = lines.map(l => l.w.observed_at).filter(Boolean).sort().at(-1) || null;
        const cut = !a.login.ok && h("p.cut", null, icon("login"), h("span", null, seen ? t(`${fmt.when(seen)}부터 확인 못 함`, `Not checked since ${fmt.when(seen)}`) : t("확인하지 못함", "Not checked")), h("button.link", {type:"button", "data-key":`cut:${a.id}`, onclick:() => QB.go({page:"accounts", account:a.id, add:"relogin"})}, t("다시 로그인","Sign in again")));
        return h("article.chartbox.small", null, h("header", null, h("h3", null, accountLink(a.id, "chart")),
            h("p.pair", null, lines.map(l => h("span", {title:l.name}, h("i.sw", {class:l.cls}),
                h("span.sr", null, l.name), h("b", null, !a.login.ok || l.w.remaining_pct === null ? "—" : `${l.w.remaining_pct}%`)))),
            has && numbers(`${W.provider(a.provider)} · ${QB.nameText(a.name)}`, lines, unit, "account:"+a.id)),
            QB.accountPace(a, history),
            has ? lineChart({named:false, W:400, H:128, ...span, top:100, unit, series:lines, spans:data.credits_spans, unseen:!a.login.ok && seen, resets:lines.flatMap(l => (l.resets || []).map(at => ({at, cls:l.cls, name:l.name}))), label:`${QB.nameText(a.name)} ${lines.map(l => `${l.name} ${l.w.remaining_pct ?? "—"}%`).join(", ")}`})
                : h("p.none", null, t("아직 관측한 값이 없습니다", "Nothing observed yet")), cut, data.truncated && h("p.cut", null, icon("info"), t("이 기간의 일부만 기록됨", "Only part of this period was recorded")));
    };

    /* ---------- columns: what was used ---------- */
    const KINDS = () => [["cached",t("캐시에서 읽음","Read from cache"),"k1"], ["written",t("캐시에 저장","Written to cache"),"k2"], ["fresh",t("새로 읽음","New input"),"k3"], ["output",t("출력","Output"),"k4"]];
    const consumption = data => {
        const metrics = [["tokens",t("토큰","Tokens"),"hash"], ["requests",t("요청","Requests"),"send"], ["tools",t("도구 호출","Tool calls"),"tool"]].filter(m => data.metrics.includes(m[0]) && (m[0] !== "tools" || data.rows.some(r => r.tools !== null)));
        const metric = metrics.some(m => m[0] === view.metric) ? view.metric : metrics[0][0];
        const provider = r => r.account.startsWith("cx") ? "codex" : "claude";
        const tokens = metric === "tokens";
        const parts = (tokens ? KINDS().filter(([k]) => data.rows.some(r => r[k] !== null && r[k] !== undefined)).map(([key, name, cls]) => ({key, name, cls, of:r => r[key] || 0}))
            : ["claude", "codex"].filter(p => QB.state.accounts.some(a => a.provider === p)).map(p => ({key:p, name:W.provider(p), cls:p, of:r => provider(r) === p ? r[metric] || 0 : 0})));
        const seen = parts.filter(p => !view.hidden.has(p.key));
        const amount = r => seen.reduce((n, p) => n + p.of(r), 0);
        const sum = (rows, f) => rows.reduce((n, r) => n + f(r), 0);
        const step = data.step === "hour" ? 3600000 : fmt.DAY;
        const slots = [];
        // 시계를 바꾸는 날은 23시간이나 25시간이므로 하루는 날짜로 센다.
        const after = at => data.step === "hour" ? at + step : new Date(at).setDate(new Date(at).getDate() + 1);
        for (let at = +new Date(data.from); at < +new Date(data.to); at = after(at)) slots.push({at, rows:[]});
        for (const r of data.rows) slots.findLast(x => x.at <= +new Date(r.at))?.rows.push(r);
        for (const x of slots) { x.parts = seen.map(p => ({...p, n:sum(x.rows, p.of)})); x.n = x.parts.reduce((n, p) => n + p.n, 0); }
        const peak = Math.max(1, ...slots.map(x => x.n));
        const highest = slots.findLastIndex(x => x.n === peak); // 같은 높이가 여럿이면 하나에만 숫자를 단다
        const base = 10 ** Math.floor(Math.log10(peak));
        const top = [1, 1.5, 2, 3, 4, 5, 8, 10].map(k => k * base).find(v => v >= peak);
        const total = slots.reduce((n, x) => n + x.n, 0);
        const everything = parts.reduce((n, p) => n + sum(data.rows, p.of), 0) || 1;
        const when = at => { const d = new Date(at); return data.step === "hour" ? `${fmt.when(at)}–${fmt.time(new Date(at + step))}` : d.toLocaleDateString(QB.locale(), {month:"numeric", day:"numeric", weekday:"short"}); };
        const tick = (at, i) => { const d = new Date(at); return data.step === "hour" ? (d.getHours() % 6 ? "" : `${String(d.getHours()).padStart(2, "0")}:00`) : slots.length > 10 && (slots.length - 1 - i) % 5 ? "" : `${d.getMonth() + 1}/${d.getDate()}`; };
        // 1픽셀도 안 되는 조각은 그리지 않는다. 억지로 그리면 줄무늬가 되고 막대가 넘친다. 숫자는 위의 이름과 표에 있다.
        const slices = x => { const all = x.parts.slice().reverse(); const drawn = all.filter(p => p.n / top > .01); return drawn.length || !x.n ? drawn : [all.reduce((a, b) => b.n > a.n ? b : a)]; };
        const tip = h("div.tipbox", {"aria-hidden":"true", hidden:true});
        const cols = h("div.cols", {class:data.step, role:"img", "aria-label":`${metrics.find(m => m[0] === metric)[1]} ${short(total)}`, onpointerleave:() => { tip.hidden = true; }}, slots.map((x, i) => h("div.colslot", {class:i === highest ? "peak" : "", onpointerenter:e => {
                tip.hidden = false; place(cols, tip, e.currentTarget.offsetLeft + e.currentTarget.offsetWidth / 2);
                tip.replaceChildren(h("b", null, when(x.at)), ...x.parts.slice().reverse().map(p => h("span", null, h("i.sw", {class:p.cls}), p.name, h("b", null, fmt.num(p.n)))), seen.length > 1 ? h("span.sum", null, t("합계","Total"), h("b", null, fmt.num(x.n))) : ""); }},
            h("div.stack", {vars:{"--v":`${x.n / top * 100}%`}}, i === highest && short(peak) !== short(top) && h("small.cap", null, h("span", null, short(x.n))), slices(x).map(p => h("i", {class:p.cls, vars:{"--n":p.n}}))), h("small.when", null, h("span", null, tick(x.at, i))))));
        const by = {account:r => r.account, model:r => r.model || t("모델 모름","Unknown model")}[view.by];
        const groups = [...data.rows.reduce((m, r) => m.set(by(r), (m.get(by(r)) || 0) + amount(r)), new Map())].map(([key, n]) => ({key, n})).filter(g => g.n).sort((a, b) => b.n - a.n);
        const most = groups[0]?.n || 1;
        const lead = groups.slice(0, 6);
        const rest = groups.slice(6).reduce((n, g) => n + g.n, 0);
        const again = () => QB.redraw();
        const missing = sum(data.rows, r => r.unmeasured || 0);
        // 예전 기록에는 출력 토큰과 도구 호출 수가 없다. 없는 것은 0이 아니므로 몇 건이 빠졌는지 말한다.
        const uncounted = sum(data.rows, r => tokens ? (r.output === null ? r.requests - (r.unmeasured || 0) : r.unrecorded?.output || 0) : metric === "tools" ? (r.tools === null ? r.requests : r.unrecorded?.tools || 0) : 0);
        const [flip, text] = QB.info(t("쓴 양","Used"), [tokens ? t("quota-baton을 거친 요청만 셉니다. 캐시에서 읽은 토큰은 이전 요청에서 이미 보낸 내용이라 한도와 요금을 훨씬 적게 씁니다. 아래 이름을 누르면 그 종류를 빼고 봅니다.", "Only requests that went through quota-baton. Tokens read from the cache were already sent before, so they use far less of the limit. Choose a name below to leave that kind out.") : t("quota-baton을 거친 것만 셉니다.", "Only what went through quota-baton."),
            tokens && missing > 0 && t(` 토큰 수를 알려 주지 않은 요청 ${fmt.num(missing)}건은 빠져 있습니다.`, ` ${fmt.num(missing)} requests reported no token count and are left out.`), uncounted > 0 && (tokens ? t(` 출력 토큰은 기록되지 않은 요청 ${fmt.num(uncounted)}건을 뺀 값입니다.`, ` Output leaves out ${fmt.num(uncounted)} requests without a recorded count.`) : t(` 기록되지 않은 요청 ${fmt.num(uncounted)}건은 빠져 있습니다.`, ` ${fmt.num(uncounted)} requests without a recorded count are left out.`)), data.incomplete && t(" 이 기간의 기록 일부가 없습니다.", " Part of this period was not recorded.")]);
        if (data.incomplete || uncounted > 0 || (tokens && missing > 0)) {
            const partial = t("일부 미측정","Partial data");
            flip.classList.add("incomplete");
            flip.setAttribute("aria-label", partial + " · " + t("쓴 양","Used"));
            flip.append(partial);
        }
        return h("section.used", {"aria-label":t("쓴 양","Used")},
            h("header", null, h("h2", null, t("쓴 양","Used"), flip), QB.choices(t("무엇을","What"), metrics, metric, v => { view.metric = v; again(); }, {key:"umetric"}),
                QB.choices(t("기간","Period"), [["24h",t("24시간","24 hours")],["7d",t("7일","7 days")],["30d",t("30일","30 days")]], view.range, v => { view.range = v; again(); }, {key:"urange"}),
                table(t("쓴 양","Used"), [t("시각","Time"), ...seen.map(p => p.name)], slots.map(x => [when(x.at), ...x.parts.map(p => fmt.num(p.n))]))), text,
            h("div.usedbody", null, h("div", null,
                h("div.keys", null, h("span.big", null, h("b", null, short(total))), parts.map(p => { const n = sum(data.rows, p.of); return h("button.key", {type:"button", "data-key":`upart:${p.key}`, "aria-pressed":String(!view.hidden.has(p.key)), title:t("눌러서 빼거나 다시 넣기","Leave out or bring back"), onclick:() => { if (view.hidden.has(p.key)) view.hidden.delete(p.key); else if (seen.length > 1) view.hidden.add(p.key); again(); }},
                    h("i.sw", {class:p.cls}), p.name, h("b", null, short(n)), h("small", null, n / everything < .01 && n ? "<1%" : `${Math.round(n / everything * 100)}%`)); })),
                h("div.plot.colplot", null, h("div.lines", {"aria-hidden":"true"}, [top, top / 2, 0].map(v => h("small", null, h("span", null, short(v))))), cols, tip)),
                h("div.lead", null, h("div.leadhead", null, QB.choices(t("나눠 보기","Split by"), [["account",t("계정","Account"),"users"],["model",t("모델","Model"),"cpu"]], view.by, v => { view.by = v; again(); }, {key:"uby"})),
                    lead.map(g => h("div.leadrow", null, h("span.leadname", null, view.by === "account" ? QB.accountLink(g.key) : g.key), h("b", {title:fmt.num(g.n)}, short(g.n)), h("i.leadbar", {class:view.by === "account" ? provider({account:g.key}) : "", vars:{"--v":`${g.n / most * 100}%`}}))), rest > 0 && h("div.leadrow", null, h("span.leadname.muted", null, t(`그 밖 ${groups.length - 6}개`, `${groups.length - 6} others`)), h("b", null, short(rest)), h("i.leadbar.other", {vars:{"--v":`${Math.min(100, rest / most * 100)}%`}})))));
    };
    QB.pages.usage = state => {
        const waiting = () => h("p.muted", null, t("불러오는 중…","Loading…"));
        const used = h("div", null, waiting());
        // 공통 일정은 과거 차트가 없거나 응답을 기다리는 동안에도 현재 상태로 표시한다.
        const providers = (span, history) => h("div.charts.wide", null, state.providers
            .filter(p => p.total || QB.sharedReset(state, p.provider) > QB.now())
            .map(p => providerChart(p, span, history)));
        const totals = h("div", null, providers(null), waiting());
        const left = h("div");
        QB.load({slot:"consumption", id:view.range, fresh:30000, node:used, read:() => QB.api.consumption({range:view.range}), draw:data => used.replaceChildren(data ? consumption(data) : ""), failed:again => used.replaceChildren(QB.loadFailed(again))});
        QB.load({slot:"history", fresh:30000, node:left, read:() => QB.api.history(), draw:data => {
            const span = {from:new Date(data.from), to:new Date(data.to)};
            const of = id => data.accounts.find(x => x.account === id) || {windows:[], credits_spans:[]};
            totals.replaceChildren(providers(span, data));
            left.replaceChildren(h("div.lefthead", null, h("h2", null, t("계정마다 남은 양","Left per account")), h("p.legend", null, h("span", null, h("i.sw.five"), t("5시간","5-hour")), h("span", null, h("i.sw.week"), t("주간","Weekly")), h("span", null, h("i.lg.gap-key"), gapLabel()), h("span", null, h("i.lg.dots"), t("예측","Forecast")), h("span", null, h("i.lg.resettip"), t("초기화","Reset")), data.accounts.some(a => a.credits_spans.length) && h("span", null, h("i.lg.creditbox"), t("유료 크레딧","Paid credits"))), data.truncated && h("p.muted", null, t("이 기간의 일부만 기록됨","Only part of this period was recorded"))),
                h("div.charts", null, ["claude", "codex"].flatMap(p => state.accounts.filter(a => a.provider === p && a.user_state !== "disabled")).map(a => accountChart(a, of(a.id), span, data))));
        }, failed:again => totals.replaceChildren(providers(null), QB.loadFailed(again))});
        return h("div.page.usagepage", null, h("h1.sr", null, t("사용량","Usage")),
            h("div.lefthead", null, h("h2", null, t("공급자별 잔량","Remaining by provider")),
                state.providers.some(p => p.usage?.pace?.length) && h("p.legend", null,
                    h("span", null, h("i.lg.dash"), t("고르게 쓸 때","Even use"))), gapControl()),
            totals, used, left);
    };
})();
