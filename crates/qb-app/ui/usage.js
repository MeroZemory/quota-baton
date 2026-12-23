"use strict";
// Usage: what was left over the past 19 hours and the forecast for the next 5.
(() => {
    const {t, h, s, icon, button, fmt} = QB;
    const W = QB.words;
    // The three sentences about a provider's total, the same here and in the summary.
    QB.totalLeft = u => u.left === null ? t("남은 양 확인 전","Amount left not known yet") : some(u.left) === "<0.1" ? t(`계정 ${u.total}개의 한도 중 0.1개 미만 남음`, `Less than 0.1 of ${u.total} accounts’ limits left`) : t(`계정 ${u.total}개의 한도 중 ${one(u.left)}개만큼 남음`, `${one(u.left)} of ${u.total} accounts’ limits left`);
    QB.totalPace = u => u.gap === null ? t("고르게 쓸 때와 비교할 값이 아직 없습니다","Nothing to compare with even use yet") : Math.abs(u.gap) < .1 ? t("고르게 쓰는 속도와 비슷합니다", "About even use") : u.gap > 0 ? t(`고르게 쓸 때보다 ${one(u.gap)}개만큼 더 남았습니다`, `${one(u.gap)} more than even use would leave`) : t(`고르게 쓸 때보다 ${one(-u.gap)}개만큼 모자랍니다`, `${one(-u.gap)} less than even use would leave`);
    QB.totalScope = u => { const x = u.excluded; return [t(`측정 ${u.measured}/${u.total}`, `Measured ${u.measured}/${u.total}`), x.paused && t(`일시정지 ${x.paused}개 제외`, `${x.paused} paused left out`), x.off && t(`꺼짐 ${x.off}개 제외`, `${x.off} off left out`), x.other && t(`확인 불가 ${x.other}개 제외`, `${x.other} unknown left out`)].filter(Boolean).join(" · "); };
    const one = n => Math.round(n * 10) / 10;
    const some = n => n > 0 && one(n) === 0 ? "<0.1" : String(one(n)); // a little left must not read as none
    QB.totalFigure = u => h("div.total", null, h("span.big", null, h("b", null, u.left === null ? "—" : some(u.left)), t(` / ${u.total}개 계정`, ` / ${u.total} accounts`)), u.gap !== null && h("span.gapchip", {class:u.gap < -.05 ? "warn" : "use", title:QB.totalPace(u)}, QB.icon(u.gap < -.05 ? "alert" : "check"), one(u.gap) === 0 ? t("고른 속도","even pace") : u.gap > 0 ? t(`고르게 쓸 때보다 ${one(u.gap)} 많음`, `${one(u.gap)} above even use`) : t(`고르게 쓸 때보다 ${one(-u.gap)} 적음`, `${one(-u.gap)} below even use`), h("span.sr", null, QB.totalPace(u))));
    QB.totalOut = u => { const x = u.excluded || {}; return [x.paused && t(`일시정지 ${x.paused}개 제외`, `${x.paused} paused left out`), x.off && t(`꺼짐 ${x.off}개 제외`, `${x.off} off left out`), x.other && t(`확인 불가 ${x.other}개 제외`, `${x.other} unknown left out`)].filter(Boolean).join(" · "); };
    // 12,400 → 1.2만 / 12K. Exact numbers are in the table behind each chart.
    const short = n => new Intl.NumberFormat(QB.locale(), {notation:"compact", maximumFractionDigits:n < 1e8 && QB.lang === "ko" && n >= 1e5 ? 0 : 1}).format(n);
    const view = QB.usageView = {metric:"tokens", range:"24h", by:"account", hidden:new Set()};

    /* ---------- lines: what is left ---------- */
    const day = d => `${d.getMonth() + 1}/${d.getDate()}`;
    const lineChart = ({named = true, W:wide, H:height, from, to, top, unit, series, steady, spans = [], unseen, resets = [], label}) => {
        const width = innerWidth < 640 ? 400 : wide; // the drawing scales with the window; a phone gets fewer units so its text stays readable
        const M = {l:34, r:8, t:16, b:20};
        const x = iso => M.l + (new Date(iso) - from) / (to - from) * (width - M.l - M.r);
        const y = v => M.t + (1 - v / top) * (height - M.t - M.b);
        const floor = height - M.b;
        const now = QB.now();
        const path = points => { let pen = "M"; return points.map(([at, v]) => { if (v === null) { pen = "M"; return ""; } const part = `${pen}${x(at).toFixed(1)} ${y(v).toFixed(1)}`; pen = "L"; return part; }).join(""); };
        const wash = points => { const runs = [[]]; for (const p of points) p[1] === null ? runs.push([]) : runs.at(-1).push(p);
            return runs.filter(r => r.length > 1).map(r => `${path(r)}L${x(r.at(-1)[0]).toFixed(1)} ${floor}L${x(r[0][0]).toFixed(1)} ${floor}Z`).join(""); };
        const known = l => l.points.filter(p => p[1] !== null);
        const hours = []; const tick = new Date(from); tick.setMinutes(0, 0, 0); tick.setHours(Math.ceil((tick.getHours() + 1) / 6) * 6);
        for (; +tick < to; tick.setHours(tick.getHours() + 6)) if (Math.abs(x(tick) - x(now)) > 34) hours.push(s("text", {x:x(tick), y:height - 4, class:tick.getHours() ? "axis mid" : "axis mid strong"}, tick.getHours() ? fmt.time(tick) : day(tick)));
        // The number stands at the end of its line; two close ones are pushed apart.
        const ends = series.filter(l => known(l).length).map(l => ({l, v:known(l).at(-1)[1], at:known(l).at(-1)[0]})).sort((a, b) => b.v - a.v).map(e => ({...e, y:y(e.v) + 4}));
        for (let i = 1; i < ends.length; i++) if (ends[i].y - ends[i - 1].y < 14) { const mid = (ends[i].y + ends[i - 1].y) / 2; ends[i - 1].y = mid - 7; ends[i].y = mid + 7; }
        const svg = s("svg", {viewBox:`0 0 ${width} ${height}`, class:"chart", role:"img", "aria-label":label},
            s("rect", {x:x(now), y:M.t, width:width - M.r - x(now), height:floor - M.t, class:"future"}),
            spans.map(([a, b]) => s("rect", {x:x(a), y:M.t, width:Math.max(2, x(b) - x(a)), height:floor - M.t, class:"credit"})),
            unseen && +new Date(unseen) < now && [s("defs", null, s("pattern", {id:"unseen", width:6, height:6, patternUnits:"userSpaceOnUse", patternTransform:"rotate(45)"}, s("line", {x1:0, y1:0, x2:0, y2:6, class:"hatch"}))),
                s("rect", {x:Math.max(M.l, x(unseen)), y:M.t, width:x(now) - Math.max(M.l, x(unseen)), height:floor - M.t, fill:"url(#unseen)"})],
            [0, top / 2, top].map(v => [s("line", {x1:M.l, x2:width - M.r, y1:y(v), y2:y(v), class:v ? "grid" : "grid base"}), s("text", {x:M.l - 6, y:y(v) + 4, class:"axis end"}, unit(v))]), hours,
            s("text", {x:x(now), y:height - 4, class:"axis mid strong"}, t("지금","Now")),
            series.filter(l => l.wash).map(l => s("path", {d:wash(l.points), class:`wash ${l.cls}`})),
            resets.filter(r => new Date(r.at) > from && new Date(r.at) <= to).map(r => s("path", {d:`M${x(r.at)} ${M.t - 9}l5 0l-5 8l-5 -8z`, class:`resetmark ${r.cls}`}, s("title", null, t(`${r.name} 초기화 ${fmt.whenLong(r.at)}`, `${r.name} reset ${fmt.whenLong(r.at)}`)))),
            steady && s("path", {d:path(steady), class:"line steady"}),
            series.map(l => l.forecast && s("path", {d:path(l.forecast), class:`line guess ${l.cls}`})),
            series.map(l => s("path", {d:path(l.points), class:`line ${l.cls}`})),
            ends.map(e => [s("circle", {cx:x(e.at), cy:y(e.v), r:4, class:`dotend ${e.l.cls}`}), named && s("text", {x:x(e.at) + 9, y:e.y - 5, class:"axis strong halo"}, unit(e.v))]));
        const cross = h("i.cross", {"aria-hidden":"true"});
        const tip = h("div.tipbox", {"aria-hidden":"true", hidden:true});
        const plot = h("div.plot", {onpointerleave:() => { tip.hidden = true; cross.hidden = true; }, onpointermove:e => {
            const box = plot.getBoundingClientRect();
            const at = +from + ((e.clientX - box.left) / box.width * width - M.l) / (width - M.l - M.r) * (to - from);
            const off = at < from || at > now || !series.some(l => known(l).length);
            tip.hidden = cross.hidden = off;
            if (off) return;
            const near = l => known(l).reduce((a, b) => Math.abs(new Date(b[0]) - at) < Math.abs(new Date(a[0]) - at) ? b : a);
            place(plot, tip, e.clientX - box.left); cross.style.setProperty("--x", `${e.clientX - box.left}px`);
            tip.replaceChildren(h("b", null, fmt.when(at)), ...series.filter(l => known(l).length).map(l => h("span", null, h("i.sw", {class:l.cls}), l.name, h("b", null, unit(near(l)[1])))));
        }}, svg, cross, tip);
        cross.hidden = true;
        return plot;
    };
    const place = (plot, tip, at) => { tip.style.setProperty("--x", `${at}px`); tip.classList.toggle("left", at > plot.clientWidth / 2); };
    const body = rows => h("tbody", null, rows.map(r => h("tr", null, r.map(x => h("td", null, x)))));
    // Long lists are filled in when they are opened.
    const table = (caption, head, rows) => {
        const out = h("details.numbers", {"data-key":`num:${caption}`}, h("summary", {title:t("숫자로 보기","Show numbers")}, QB.icon("table"), h("span.sr", null, `${caption}: ${t("숫자로 보기","Show numbers")}`)),
        h("div.scroll", null, h("table", null, h("caption.sr", null, caption), h("thead", null, h("tr", null, head.map(x => h("th", null, x)))), body(typeof rows === "function" ? [] : rows))));
        if (typeof rows === "function") out.addEventListener("toggle", () => { if (out.open) out.querySelector("tbody").replaceWith(body(rows())); });
        return out;
    };
    const numbers = (caption, lines, unit) => table(caption, [t("시각","Time"), ...lines.map(l => l.name)], () => {
        // Every reading of every line, newest first; a line without a reading at that time keeps its last one.
        const next = lines.map(() => 0), last = lines.map(() => null);
        return [...new Set(lines.flatMap(l => l.points.map(p => +new Date(p[0]))))].sort((a, b) => a - b).map(at => [fmt.when(at), ...lines.map((l, i) => {
            while (next[i] < l.points.length && +new Date(l.points[next[i]][0]) <= at) last[i] = l.points[next[i]++][1];
            return last[i] === null ? "—" : unit(last[i]);
        })]).reverse();
    });

    const providerChart = (p, span) => {
        const u = p.usage;
        const name = W.provider(p.provider);
        const lines = [{name:t("남은 양","left"), points:u.points, cls:p.provider, wash:true}];
        const unit = some;
        const [flip, text] = QB.info(`${name} ${t("합계","total")}`, `${QB.totalLeft(u)}. ${QB.totalPace(u)}. ${t("요금제 크기와 관계없이 계정 하나를 1로 셉니다. ", "Every account counts as 1, whatever its plan. ")}${QB.totalScope(u)}`);
        return h("article.chartbox", null, h("header", null, h("h2", null, QB.providerMark(p.provider), h("span", {"aria-hidden":"true"}, name), flip), QB.totalFigure(u), numbers(name, lines, unit)), text,
            lineChart({W:560, H:190, ...span, top:u.total, unit, series:lines, steady:u.pace, label:`${name}: ${QB.totalLeft(u)}. ${QB.totalPace(u)}`}));
    };
    const accountChart = (a, data, span) => {
        // Its two numbers are in the heading already.
        const lines = QB.mainWindows(a).map((w, i) => w && ({w, cls:i ? "week" : "five", wash:!i, ...(data.windows.find(x => x.name === w.name) || {points:[]}), name:W.window(w), ...(a.login.ok ? {} : {forecast:null})})).filter(Boolean);
        const unit = v => `${Math.round(v)}%`;
        const has = lines.some(l => l.points.some(p => p[1] !== null));
        const seen = lines.map(l => l.w.observed_at).filter(Boolean).sort().at(-1) || null;
        const cut = !a.login.ok && h("p.cut", null, icon("login"), h("span", null, seen ? t(`${fmt.when(seen)}부터 확인 못 함`, `Not checked since ${fmt.when(seen)}`) : t("확인하지 못함", "Not checked")), h("button.link", {type:"button", "data-key":`cut:${a.id}`, onclick:() => QB.go({page:"accounts", account:a.id, add:"relogin"})}, t("다시 로그인","Sign in again")));
        return h("article.chartbox.small", null, h("header", null, h("h3", null, QB.accountLink(a.id)), h("p.pair", null, lines.map(l => h("span", {title:l.name}, h("i.sw", {class:l.cls}), h("span.sr", null, l.name), h("b", null, !a.login.ok || l.w.remaining_pct === null ? "—" : `${l.w.remaining_pct}%`)))), has && numbers(QB.nameText(a.name), lines, unit)),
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
        const totals = h("div", null, waiting());
        const left = h("div");
        QB.load({slot:"consumption", id:view.range, fresh:30000, node:used, read:() => QB.api.consumption({range:view.range}), draw:data => used.replaceChildren(data ? consumption(data) : ""), failed:again => used.replaceChildren(QB.loadFailed(again))});
        QB.load({slot:"history", fresh:30000, node:left, read:() => QB.api.history(), draw:data => {
            const span = {from:new Date(data.from), to:new Date(data.to)};
            const of = id => data.accounts.find(x => x.account === id) || {windows:[], credits_spans:[]};
            totals.replaceChildren(h("div.charts.wide", null, state.providers.filter(p => p.usage).map(p => providerChart(p, span))));
            left.replaceChildren(h("div.lefthead", null, h("h2", null, t("계정마다 남은 양","Left per account")), h("p.legend", null, h("span", null, h("i.sw.five"), t("5시간","5-hour")), h("span", null, h("i.sw.week"), t("주간","Weekly")), h("span", null, h("i.lg.dots"), t("예측","Forecast")), h("span", null, h("i.lg.resettip"), t("초기화","Reset")), data.accounts.some(a => a.credits_spans.length) && h("span", null, h("i.lg.creditbox"), t("유료 크레딧","Paid credits"))), data.truncated && h("p.muted", null, t("관측한 값이 없는 구간은 비워 둡니다","Gaps are periods with no readings"))),
                h("div.charts", null, ["claude", "codex"].flatMap(p => state.accounts.filter(a => a.provider === p && a.user_state !== "disabled")).map(a => accountChart(a, of(a.id), span))));
        }, failed:again => totals.replaceChildren(QB.loadFailed(again))});
        return h("div.page.usagepage", null, h("h1.sr", null, t("사용량","Usage")), h("div.lefthead", null, h("h2", null, t("주간 한도에서 남은 양","Weekly limits left")), h("p.legend", null, h("span", null, h("i.lg.dash"), t("고르게 쓸 때","Even use")))), totals, used, left);
    };
})();
