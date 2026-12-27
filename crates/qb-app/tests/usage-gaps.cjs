"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");

const minute = 60000;
const start = Date.parse("2026-12-27T03:00:00Z");
const iso = m => new Date(start + m * minute).toISOString();
const observed = samples => samples.map(([m, v]) => [iso(m), v]);
const element = (tag, attrs, ...children) => ({
    tag, attrs:attrs || {}, dataset:{}, children:children.flat(Infinity).filter(x => x != null && x !== false),
    style:{setProperty() {}}, classList:{toggle() {}}, clientWidth:400,
    getBoundingClientRect:() => ({left:0, width:400}),
    replaceChildren(...items) { this.children = items.flat(Infinity); },
    replaceWith(item) { Object.assign(this, item); },
    addEventListener(type, listener) { this.attrs["on" + type] = listener; },
    querySelector(tag) { return find(this, el => el.tag === tag); }
});
const all = (node, match) => node?.tag
    ? [...(match(node) ? [node] : []), ...node.children.flatMap(child => all(child, match))] : [];
const find = (node, match) => all(node, match)[0];
const classed = (node, name) => all(node, el => el.attrs.class?.split(" ").includes(name));
const contents = node => node?.tag ? node.children.map(contents).join(" ") : String(node);
const store = new Map();
globalThis.localStorage = {getItem:key => store.get(key), setItem:(key,value) => store.set(key,value)};
globalThis.innerWidth = 400;
const account = {id:"a", provider:"codex", user_state:"active", login:{ok:true}, name:"A", windows:[
    {name:"5h", remaining_pct:22}, {name:"7d", remaining_pct:40}
]};
const render = (windows, usage) => {
    const history = {from:iso(0), to:iso(100), accounts:[{account:"a", windows, credits_spans:[]}]};
    globalThis.QB = {
        pages:{}, h:element, s:element, t:(_ko,en) => en, icon:() => null, api:{}, redraw() {},
        words:{provider:p => p, window:w => w.name},
        fmt:{time:() => "", when:n => new Date(n).toISOString(), whenLong:n => new Date(n).toISOString()},
        accountLink:id => element("a", null, id), mainWindows:a => a.windows, nameText:name => name,
        now:() => start + 80 * minute, load:({slot, draw}) => draw(slot === "history" ? history : null)
    };
    delete require.cache[require.resolve("../ui/usage.js")];
    require("../ui/usage.js");
    QB.providerOverview = (_p, _history, opts) => [opts.plot, opts.table];
    return QB.pages.usage({accounts:[account], providers:usage ? [{provider:"codex", total:1, usage}] : [], settings:{}});
};
const select = node => find(node, el => el.tag === "select");
const numTable = (plot, id) => {
    const details = find(plot, el => el.attrs["data-key"] === "num:" + id);
    details.open = true;
    details.attrs.ontoggle();
    return details.querySelector("tbody").children.map(row => row.children.map(contents));
};
const hover = (plot, at) => {
    plot.attrs.onpointermove({clientX:34 + at / 100 * (400 - 34 - 8)});
    return contents(find(plot, el => el.tag === "div.tipbox"));
};

test("계정은 관측 사이가 12분을 넘을 때만 공백을 만들고 예측선과 채움을 구분한다", () => {
    const points = observed([[2, 90], [7, 90], [19, 80], [32, 60], [37, 58]]);
    const page = render([{name:"5h", points, forecast:observed([[80, 58], [95, 30]])}]);
    const solid = classed(page, "line").find(el => el.attrs.class === "line five");
    const [gap] = classed(page, "gap");
    const [wash] = classed(page, "wash");
    assert.match(solid.attrs.d, /^M[^M]+L[^M]+L[^M]+M[^M]+L[^M]+$/);
    assert.match(gap.attrs.d, /^M[^L]+L[^L]+$/);
    assert.equal(wash.attrs.d.match(/Z/g).length, 2);
    assert.equal(classed(page, "guess").length, 1);
    const plot = find(page, el => el.tag === "div.plot");
    assert.match(hover(plot, 25), /5h No reading/);
    assert.match(hover(plot, 10), /5h 90%/);
    const rows = numTable(page, "account:a");
    assert.equal(rows.length, points.length);
    assert.deepEqual(rows[0], [iso(37), "58%", "—"]);
});

test("명시적인 null과 초기화 시각 사이에는 계정 점선을 그리지 않는다", () => {
    const page = render([
        {name:"5h", points:observed([[2, 80], [18, null], [40, 60]]), resets:[]},
        {name:"7d", points:observed([[2, 40], [32, 35], [52, 80], [56, 78]]), resets:[iso(52)]}
    ]);
    assert.equal(classed(page, "gap").length, 1);
    assert.equal(classed(page, "gap")[0].attrs.class, "line gap week");
    const plot = find(page, el => el.tag === "div.plot");
    assert.match(hover(plot, 22), /5h No reading/);
    assert.match(hover(plot, 45), /7d No reading/);
    const rows = numTable(page, "account:a");
    assert.deepEqual(rows.find(row => row[0] === iso(40)), [iso(40), "60%", "—"]);
    assert.deepEqual(rows.find(row => row[0] === iso(18)), [iso(18), "—", "—"]);
});

test("공급자는 명시된 공백의 양끝을 잇고 내부 유도값을 숨기며 null 구간을 비워 둔다", () => {
    const usage = {total:1, left:.2, gap:null, points:observed([[2,.9], [7,.9], [20,.8], [37,.6], [37,.5],
        [42,.5], [43,null], [60,.3], [76,.25]]), observation_gaps:[[iso(7), iso(37)], [iso(42), iso(60)]]};
    const page = render([], usage);
    assert.equal(classed(page, "gap").length, 1);
    const slope = classed(page, "gap")[0].attrs.d;
    assert.match(slope, /^M[^L]+L[^L]+$/);
    const solid = classed(page, "line").find(el => el.attrs.class === "line codex").attrs.d;
    assert.ok(solid.includes("M" + slope.split("L")[1] + "L"));
    assert.ok(slope.endsWith(" 85.0"), "공급자 점선은 다음 관측값 0.5에 닿는다");
    const plot = find(page, el => el.tag === "div.plot");
    assert.match(hover(plot, 20), /left No reading/);
    assert.match(hover(plot, 47), /left No reading/);
    const rows = numTable(page, "provider:codex");
    assert.equal(rows.some(row => row[0] === iso(20)), false);
    assert.deepEqual(rows.find(row => row[0] === iso(37)), [iso(37), "0.5"]);
    assert.match(solid, /M[^M]+L[^M]+M[^M]+L[^M]+M[^M]+L[^M]+$/);

    select(page).attrs.onchange({currentTarget:{value:"step"}});
    const reopened = render([], usage);
    assert.equal(select(reopened).children.find(o => o.attrs.selected).attrs.value, "step");
    const step = classed(reopened, "gap")[0].attrs.d;
    const coords = step.match(/\d+\.\d+/g);
    assert.equal(coords.length, 6);
    assert.equal(coords[1], coords[3]);
    assert.equal(coords[2], coords[4]);
    store.clear();
});
