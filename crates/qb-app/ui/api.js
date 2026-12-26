"use strict";
// The only place that talks to the program behind this window. Every request is
// one POST to this page's own origin; the program wakes the page with events
// that carry no data, and the page then reads what it needs.
window.QB ??= {};
(() => {
    let last = null, lostSince = null, handlers = {};
    const post = async (op, args = {}) => {
        const {revision, paid_revision, ...rest} = args;
        const response = await fetch("/api", {method:"POST", headers:{"content-type":"application/json"}, body:JSON.stringify({op, revision, paid_revision, args:rest})});
        if (!response.ok) throw new Error("no answer");
        return response.json();
    };
    const seen = state => { last = state; lostSince = null; };
    const lose = () => {
        if (lostSince) return;
        lostSince = last?.data_at ?? new Date().toISOString();
        handlers.onLost?.({since:lostSince});
    };
    const data = async (op, args) => {
        const r = await post(op, args);
        if (!r.ok) throw Object.assign(new Error(r.error), {code:r.error, detail:r.detail});
        return r.data;
    };
    // Wakes that arrive during a read are answered by one more read.
    let reading = false, again = false;
    const read = async () => {
        if (reading) { again = true; return; }
        reading = true;
        try {
            do {
                again = false;
                const r = await post("read");
                if (r.ok) { seen(r.state); handlers.onState?.(r.state); } else lose();
            } while (again);
        } catch { lose(); } finally { reading = false; }
    };
    const act = async (op, args) => {
        const r = await post(op, args);
        // Neither done nor refused for certain: the caller must not send it again.
        if (r.unknown) throw Object.assign(new Error("unknown"), {code:r.error, detail:r.detail});
        if (r.state) seen(r.state);
        // Saved, but the core could not be read afterwards.
        if (r.lost || (r.ok && r.state === null)) queueMicrotask(lose);
        return r;
    };
    QB.now = () => Date.now();
    QB.api = {
        async connect(given) {
            handlers = given;
            // The page takes nothing in before it has shown the first state.
            let shown;
            const ready = new Promise(done => { shown = done; });
            addEventListener("qb:changed", () => ready.then(read));
            addEventListener("qb:route", async () => {
                await ready;
                const r = await post("route").catch(() => null);
                if (r?.route) handlers.onRoute?.(r.route);
            });
            const r = await post("connect");
            if (r.lost) { last = r.state; queueMicrotask(lose); } else seen(r.state);
            setTimeout(shown);
            return {state:r.state, route:r.route};
        },
        // What was used, by hour or day. Null: this core does not count it.
        consumption:({range}) => data("consumption", {range}),
        history:() => data("history"),
        activity:({days}) => data("activity", {days}),
        // Asked of the provider each time. Null: this core cannot ask.
        training:id => data("training", {id}),
        conversation:id => data("conversation", {id}),
        act,
    };
})();
