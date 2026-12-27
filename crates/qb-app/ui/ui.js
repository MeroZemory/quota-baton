"use strict";
// DOM helpers. Text always goes in as text; there is no innerHTML in this app.
(() => {
    const h = QB.h = (tag, attrs, ...children) => {
        const [name, ...classes] = tag.split(".");
        const el = document.createElement(name || "div");
        if (classes.length) el.className = classes.join(" ");
        for (const [key, value] of Object.entries(attrs || {})) {
            if (value === undefined || value === null || value === false) continue;
            if (key.startsWith("on")) el.addEventListener(key.slice(2), value);
            else if (key === "class") el.className += (el.className ? " " : "") + value;
            else if (key === "vars") for (const [k, v] of Object.entries(value)) el.style.setProperty(k, v);
            else if (key === "value") el.value = value;
            else if (key === "checked" || key === "disabled" || key === "hidden" || key === "inert") el[key] = true;
            else el.setAttribute(key, value === true ? "" : value);
        }
        add(el, children);
        return el;
    };
    const add = (el, children) => {
        for (const child of children.flat(Infinity)) {
            if (child === null || child === undefined || child === false || child === "") continue;
            el.append(child instanceof Node ? child : String(child));
        }
        return el;
    };
    const NS = "http://www.w3.org/2000/svg";
    const s = QB.s = (tag, attrs, ...children) => {
        const el = document.createElementNS(NS, tag);
        for (const [key, value] of Object.entries(attrs || {})) if (value !== undefined && value !== null) el.setAttribute(key, value);
        return add(el, children);
    };
    // Outline icons from Lucide (ISC license, see LICENSE-Lucide.txt).
    const paths = {
        send:["M22 2 11 13","m22 2-7 20-4-9-9-4Z"],
        tool:["M14.7 6.3a1 1 0 0 0 0 1.4l1.6 1.6a1 1 0 0 0 1.4 0l3.77-3.77a6 6 0 0 1-7.94 7.94l-6.91 6.91a2.12 2.12 0 0 1-3-3l6.91-6.91a6 6 0 0 1 7.94-7.94l-3.76 3.76z"],
        users:["M16 21v-2a4 4 0 0 0-4-4H6a4 4 0 0 0-4 4v2", "M5 7a4 4 0 1 0 8 0a4 4 0 1 0 -8 0", "M22 21v-2a4 4 0 0 0-3-3.87", "M16 3.13a4 4 0 0 1 0 7.75"],
        chat:["M7.9 20A9 9 0 1 0 4 16.1L2 22Z"],
        chart:["M3 3v16a2 2 0 0 0 2 2h16", "M18 17V9", "M13 17V5", "M8 17v-3"],
        history:["M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8", "M3 3v5h5", "M12 7v5l4 2"],
        gear:["M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z", "M9 12a3 3 0 1 0 6 0a3 3 0 1 0 -6 0"],
        hourglass:["M5 22h14", "M5 2h14", "M17 22v-4.172a2 2 0 0 0-.586-1.414L12 12l-4.414 4.414A2 2 0 0 0 7 17.828V22", "M7 2v4.172a2 2 0 0 0 .586 1.414L12 12l4.414-4.414A2 2 0 0 0 17 6.172V2"],
        mail:["M4 4h16a2 2 0 0 1 2 2v12a2 2 0 0 1 -2 2h-16a2 2 0 0 1 -2 -2v-12a2 2 0 0 1 2 -2z", "m22 7-8.97 5.7a1.94 1.94 0 0 1-2.06 0L2 7"],
        calendar:["M8 2v4", "M16 2v4", "M5 4h14a2 2 0 0 1 2 2v14a2 2 0 0 1 -2 2h-14a2 2 0 0 1 -2 -2v-14a2 2 0 0 1 2 -2z", "M3 10h18"],
        terminal:["M4 17 10 11 4 5", "M12 19L20 19"],
        spark:["M12 6v12", "M17.196 9 6.804 15", "m6.804 9 10.392 6"],
        layers:["M12.83 2.18a2 2 0 0 0-1.66 0L2.6 6.08a1 1 0 0 0 0 1.83l8.58 3.91a2 2 0 0 0 1.66 0l8.58-3.9a1 1 0 0 0 0-1.83z", "M2 12a1 1 0 0 0 .58.91l8.6 3.91a2 2 0 0 0 1.65 0l8.58-3.9A1 1 0 0 0 22 12", "M2 17a1 1 0 0 0 .58.91l8.6 3.91a2 2 0 0 0 1.65 0l8.58-3.9A1 1 0 0 0 22 17"],
        star:["M12 2.5l2.9 6 6.6.9-4.8 4.6 1.2 6.5L12 17.4l-5.9 3.1 1.2-6.5L2.5 9.4l6.6-.9z"],
        nochat:["M20.6 8.5A9 9 0 0 1 7.9 20L2 22l2-5.9a9 9 0 0 1-.6-7", "M7 4.6A9 9 0 0 1 17.4 5", "M2 2l20 20"],
        bell:["M10.268 21a2 2 0 0 0 3.464 0", "M3.262 15.326A1 1 0 0 0 4 17h16a1 1 0 0 0 .74-1.673C19.41 13.956 18 12.499 18 8A6 6 0 0 0 6 8c0 4.499-1.411 5.956-2.738 7.326"],
        lang:["m5 8 6 6", "m4 14 6-6 2-3", "M2 5h12", "M7 2h1", "m22 22-5-10-5 10", "M14 18h6"],
        palette:["M13 6.5a0.5 0.5 0 1 0 1 0a0.5 0.5 0 1 0 -1 0", "M17 10.5a0.5 0.5 0 1 0 1 0a0.5 0.5 0 1 0 -1 0", "M8 7.5a0.5 0.5 0 1 0 1 0a0.5 0.5 0 1 0 -1 0", "M6 12.5a0.5 0.5 0 1 0 1 0a0.5 0.5 0 1 0 -1 0", "M12 2C6.5 2 2 6.5 2 12s4.5 10 10 10c.926 0 1.648-.746 1.648-1.688 0-.437-.18-.835-.437-1.125-.29-.289-.438-.652-.438-1.125a1.64 1.64 0 0 1 1.668-1.668h1.996c3.051 0 5.555-2.503 5.555-5.554C21.965 6.012 17.461 2 12 2z"],
        fork:["M9 18a3 3 0 1 0 6 0a3 3 0 1 0 -6 0", "M3 6a3 3 0 1 0 6 0a3 3 0 1 0 -6 0", "M15 6a3 3 0 1 0 6 0a3 3 0 1 0 -6 0", "M18 9v2c0 .6-.4 1-1 1H7c-.6 0-1-.4-1-1V9", "M12 12v3"],
        table:["M12 3v18", "M5 3h14a2 2 0 0 1 2 2v14a2 2 0 0 1 -2 2h-14a2 2 0 0 1 -2 -2v-14a2 2 0 0 1 2 -2z", "M3 9h18", "M3 15h18"],
        chatplus:["M7.9 20A9 9 0 1 0 4 16.1L2 22Z", "M8 12h8", "M12 8v8"],
        target:["M2 12a10 10 0 1 0 20 0a10 10 0 1 0 -20 0", "M6 12a6 6 0 1 0 12 0a6 6 0 1 0 -12 0", "M10 12a2 2 0 1 0 4 0a2 2 0 1 0 -4 0"],
        stop:["m15 9-6 6", "M2.586 16.726A2 2 0 0 1 2 15.312V8.688a2 2 0 0 1 .586-1.414l4.688-4.688A2 2 0 0 1 8.688 2h6.624a2 2 0 0 1 1.414.586l4.688 4.688A2 2 0 0 1 22 8.688v6.624a2 2 0 0 1-.586 1.414l-4.688 4.688a2 2 0 0 1-1.414.586H8.688a2 2 0 0 1-1.414-.586z", "m9 9 6 6"],
        hash:["M4 9L20 9", "M4 15L20 15", "M10 3L8 21", "M16 3L14 21"],
        tray:["M5 3h14a2 2 0 0 1 2 2v14a2 2 0 0 1 -2 2h-14a2 2 0 0 1 -2 -2v-14a2 2 0 0 1 2 -2z", "M3 15h18"],
        textline:["M5 4h1a3 3 0 0 1 3 3 3 3 0 0 1 3-3h1", "M13 20h-1a3 3 0 0 1-3-3 3 3 0 0 1-3 3H5", "M5 16H4a2 2 0 0 1-2-2v-4a2 2 0 0 1 2-2h1", "M13 8h7a2 2 0 0 1 2 2v4a2 2 0 0 1-2 2h-7", "M9 7v10"],
        zap:["M4 14a1 1 0 0 1-.78-1.63l9.9-10.2a.5.5 0 0 1 .86.46l-1.92 6.02A1 1 0 0 0 13 10h7a1 1 0 0 1 .78 1.63l-9.9 10.2a.5.5 0 0 1-.86-.46l1.92-6.02A1 1 0 0 0 11 14z"],
        doorclosed:["M20.5 14.9A9 9 0 0 0 9.1 3.5", "m2 2 20 20", "M5.6 5.6C3 8.3 2.2 12.5 4 16l-2 6 6-2c3.4 1.8 7.6 1.1 10.3-1.7"],
        wallet:["M19 7V4a1 1 0 0 0-1-1H5a2 2 0 0 0 0 4h15a1 1 0 0 1 1 1v4h-3a2 2 0 0 0 0 4h3a1 1 0 0 0 1-1v-2a1 1 0 0 0-1-1", "M3 5v14a2 2 0 0 0 2 2h15a1 1 0 0 0 1-1v-4"],
        sum:["M4 3h5a1 1 0 0 1 1 1v7a1 1 0 0 1 -1 1h-5a1 1 0 0 1 -1 -1v-7a1 1 0 0 1 1 -1z", "M15 3h5a1 1 0 0 1 1 1v3a1 1 0 0 1 -1 1h-5a1 1 0 0 1 -1 -1v-3a1 1 0 0 1 1 -1z", "M15 12h5a1 1 0 0 1 1 1v7a1 1 0 0 1 -1 1h-5a1 1 0 0 1 -1 -1v-7a1 1 0 0 1 1 -1z", "M4 16h5a1 1 0 0 1 1 1v3a1 1 0 0 1 -1 1h-5a1 1 0 0 1 -1 -1v-3a1 1 0 0 1 1 -1z"],
        cpu:["M6 4h12a2 2 0 0 1 2 2v12a2 2 0 0 1 -2 2h-12a2 2 0 0 1 -2 -2v-12a2 2 0 0 1 2 -2z", "M10 9h4a1 1 0 0 1 1 1v4a1 1 0 0 1 -1 1h-4a1 1 0 0 1 -1 -1v-4a1 1 0 0 1 1 -1z", "M15 2v2", "M15 20v2", "M2 15h2", "M2 9h2", "M20 15h2", "M20 9h2", "M9 2v2", "M9 20v2"],
        fast:["m7 6 5 5 5-5", "m7 13 5 5 5-5"],
        activity:["M22 12h-2.48a2 2 0 0 0-1.93 1.46l-2.35 8.36a.25.25 0 0 1-.48 0L9.24 2.18a.25.25 0 0 0-.48 0l-2.35 8.36A2 2 0 0 1 4.49 12H2"],
        check:["M20 6 9 17l-5-5"],
        door:["M18 6 6 18","M8 3h8a2 2 0 0 1 2 2v0","M6 9v10a2 2 0 0 0 2 2h8a2 2 0 0 0 2-2v-8"],
        pause:["M9 5v14","M15 5v14"],
        play:["M7 4v16l13-8z"],
        power:["M12 2v10","M18.4 6.6a9 9 0 1 1-12.77.04"],
        eyeoff:["M10.733 5.076a10.744 10.744 0 0 1 11.205 6.575 1 1 0 0 1 0 .696 10.747 10.747 0 0 1-1.444 2.49","M14.084 14.158a3 3 0 0 1-4.242-4.242","M17.479 17.499a10.75 10.75 0 0 1-15.417-5.151 1 1 0 0 1 0-.696 10.75 10.75 0 0 1 4.446-5.143","m2 2 20 20"],
        ban:["M12 2a10 10 0 1 0 0 20 10 10 0 0 0 0-20","m4.9 4.9 14.2 14.2"],
        shield:["M20 13c0 5-3.5 7.5-7.66 8.95a1 1 0 0 1-.67-.01C7.5 20.5 4 18 4 13V6a1 1 0 0 1 1-1c2 0 4.5-1.2 6.24-2.72a1.17 1.17 0 0 1 1.52 0C14.51 3.81 17 5 19 5a1 1 0 0 1 1 1z"],
        coins:["M14 8A6 6 0 1 1 2 8a6 6 0 0 1 12 0","M18.09 10.37A6 6 0 1 1 10.34 18","M7 6h1v4"],
        refresh:["M3 12a9 9 0 0 1 9-9 9.75 9.75 0 0 1 6.74 2.74L21 8","M21 3v5h-5","M21 12a9 9 0 0 1-9 9 9.75 9.75 0 0 1-6.74-2.74L3 16","M8 16H3v5"],
        login:["M15 3h4a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2h-4","m10 17 5-5-5-5","M15 12H3"],
        alert:["m21.73 18-8-14a2 2 0 0 0-3.48 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.73-3","M12 9v4","M12 17h.01"],
        info:["M12 2a10 10 0 1 0 0 20 10 10 0 0 0 0-20","M12 16v-4","M12 8h.01"],
        plus:["M5 12h14","M12 5v14"],
        key:["M2.586 17.414A2 2 0 0 0 2 18.828V21a1 1 0 0 0 1 1h3a1 1 0 0 0 1-1v-1a1 1 0 0 1 1-1h1a1 1 0 0 0 1-1v-1a1 1 0 0 1 1-1h.172a2 2 0 0 0 1.414-.586l.814-.814a6.5 6.5 0 1 0-4-4z","M16.5 7.5h.01"],
        back:["m12 19-7-7 7-7","M19 12H5"],
        close:["M18 6 6 18","m6 6 12 12"],
        copy:["M10 8h10a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H10a2 2 0 0 1-2-2V10a2 2 0 0 1 2-2z","M4 16a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h10a2 2 0 0 1 2 2"],
        ticket:["M2 9a3 3 0 0 1 0 6v2a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2v-2a3 3 0 0 1 0-6V7a2 2 0 0 0-2-2H4a2 2 0 0 0-2 2Z","M13 5v2","M13 17v2","M13 11v2"],
        trash:["M3 6h18","M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6","M8 6V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2"],
        search:["M19 11a8 8 0 1 1-16 0 8 8 0 0 1 16 0","m21 21-4.3-4.3"],
        external:["M15 3h6v6","M10 14 21 3","M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6"],
        file:["M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z","M14 2v4a2 2 0 0 0 2 2h4"],
        folder:["M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z"],
        right:["m9 18 6-6-6-6"],
        down:["m6 9 6 6 6-6"],
        clock:["M12 2a10 10 0 1 0 0 20 10 10 0 0 0 0-20","M12 6v6l4 2"],
        move:["M8 3 4 7l4 4","M4 7h16","m16 21 4-4-4-4","M20 17H4"],
        sun:["M16 12a4 4 0 1 1-8 0 4 4 0 0 1 8 0","M12 2v2","M12 20v2","m4.93 4.93 1.41 1.41","m17.66 17.66 1.41 1.41","M2 12h2","M20 12h2","m6.34 17.66-1.41 1.41","m19.07 4.93-1.41 1.41"],
        moon:["M12 3a6 6 0 0 0 9 9 9 9 0 1 1-9-9Z"],
        monitor:["M4 3h16a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2z","M8 21h8","M12 17v4"],
        rows:["M5 3h14a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2z","M3 12h18"],
        columns:["M5 3h14a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2z","M12 3v18"],
        line:["M5 12h14"],
        above:["M5 3h14a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2z","M3 9h18"],
    };
    QB.icon = (name, cls = "") => s("svg", {viewBox:"0 0 24 24", class:`i ${cls}`, "aria-hidden":"true", focusable:"false"},
        (paths[name] || paths.info).map(d => s("path", {d})));

    // key keeps focus on the same control across re-renders.
    QB.button = (label, onclick, {icon, kind = "", key, disabled, title, only, live} = {}) =>
        h("button.btn", {type:"button", class:`${kind}${only ? " only" : ""}`, onclick, "data-key":key, "data-live":live, disabled,
            "aria-label":only ? label : undefined, title:title || (only ? label : undefined)},
            icon && QB.icon(icon), !only && h("span", null, label));
    // On/off: the text says what is true now, the switch shows and changes it.
    QB.toggle = (label, on, onchange, {key, disabled, words} = {}) => {
        const [yes, no] = words || [QB.t("켜짐","On"), QB.t("꺼짐","Off")];
        return h("button.toggle", {type:"button", role:"switch", "aria-checked":String(!!on), "aria-label":label, "data-key":key, disabled,
            onclick:() => onchange(!on)}, h("i.knob"), h("span", null, on ? yes : no));
    };
    QB.choices = (label, items, current, onpick, {key, wrap} = {}) =>
        h("div.choices", {role:"group", "aria-label":label, class:wrap ? "wrap" : ""}, items.map(([value, text, icon, count]) =>
            h("button", {type:"button", "aria-pressed":String(value === current), "data-key":`${key}:${value}`,
                onclick:() => value !== current && onpick(value)}, icon && QB.icon(icon), h("span", null, text),
                count !== undefined && h("small", null, String(count)))));
    QB.number = (id, value, {min = 0, max = 100, unit = "%", label, oninput, step, invalid, describedby} = {}) =>
        h("span.unit", {class:invalid ? "bad" : ""}, h("input", {id, "data-key":id, type:"text", inputmode:step ? "decimal" : "numeric", value:String(value ?? ""),
            maxlength:"7", "data-min":min, "data-max":max, "aria-label":label, "aria-invalid":invalid ? "true" : undefined, "aria-describedby":describedby,
            autocomplete:"off", oninput}), unit && h("span", {"aria-hidden":"true"}, unit));
    // Explanations wait behind one button beside what they explain. What costs money or
    // is a live value stays visible ({show:true}).
    const opened = new Set();
    QB.info = (about, note, {id, block} = {}) => {
        const key = `info:${id || about}`;
        const text = h(block ? "div.note" : "p.note", {id, hidden:!opened.has(key)}, note);
        const flip = h("button.info", {type:"button", "data-key":key, "aria-expanded":String(opened.has(key)), "aria-label":QB.t(`설명: ${about}`, `About: ${about}`), title:QB.t("설명","About this"), onclick:() => {
            text.hidden = !text.hidden; opened[text.hidden ? "delete" : "add"](key); flip.setAttribute("aria-expanded", String(!text.hidden)); }}, QB.icon("info"));
        if (id) flip.setAttribute("aria-controls", id);
        return [flip, text];
    };
    const plain = label => h("i", null, label).textContent;
    QB.row = (label, control, note, {id, cls = "", show} = {}) => {
        const [flip, text] = note && !show ? QB.info(plain(copyOf(label)), note) : [null, note && h("p.note", null, note)];
        return h("div.row", {class:cls}, h("div.k", {id}, label, flip), h("div.v", null, control, text));
    };
    const copyOf = label => [label].flat(Infinity).map(x => x instanceof Node ? x.cloneNode(true) : x);
    QB.section = (title, ...body) => h("section.sec", null, h("h3", null, title), ...body);

    // The screen is rebuilt on every change. What was read last stays in view, and
    // a newer reading replaces it through a redraw, which keeps focus and scroll.
    const kept = new Map();   // slot: what was read last
    const shown = new Map();  // slot: where it is on the screen now
    const under = new Set();  // readings on their way
    QB.loadFailed = again => h("p.none", null, QB.t("불러오지 못했습니다. ","Could not load. "), QB.button(QB.t("다시 시도","Try again"), again, {icon:"refresh", kind:"small"}));
    // Something newer than the last reading is known. Without data the next draw reads again.
    QB.loaded = (slot, id, data) => { kept.delete(slot); if (data !== undefined) kept.set(slot, {one:`${slot}:${id}:${QB.lang}`, data, at:Date.now()}); QB.refresh(); };
    QB.load = ({slot, id = "", fresh = 1000, node, read, draw, failed}) => {
        const one = `${slot}:${id}:${QB.lang}`;
        const had = kept.get(slot)?.one === one ? kept.get(slot) : null;
        shown.set(slot, {one, node, failed});
        if (had) draw(had.data);
        const ask = async () => {
            if (under.has(one)) return;
            under.add(one);
            const seen = () => { const x = shown.get(slot); return x.one === one && x.node.isConnected ? x : null; };
            try {
                const data = await read();
                kept.set(slot, {one, data, at:Date.now()});
                if (JSON.stringify(had?.data) !== JSON.stringify(data) && seen()) QB.refresh();
            } catch { if (!had) seen()?.failed(ask); } finally { under.delete(one); }
        };
        if (!had || Date.now() - had.at >= fresh) ask();
    };

    // One dialog for every confirmation. Focus starts on Cancel; Enter never confirms by accident.
    QB.ask = ({title, body, confirm, danger, acknowledge, phrase, cancel}) => new Promise(resolve => {
        const dialog = document.getElementById("dialog");
        const back = document.activeElement?.dataset?.key;
        const ok = QB.button(confirm, () => finish(phrase ? input.value : true), {kind:danger ? "danger solid" : "primary", disabled:!!(acknowledge || phrase)});
        const no = QB.button(cancel || QB.t("취소","Cancel"), () => finish(false));
        const input = phrase && h("input", {id:"phrase", autocomplete:"off", spellcheck:"false", oninput:() => { ok.disabled = input.value !== phrase; },
            onpaste:e => e.preventDefault(), ondrop:e => e.preventDefault()});
        const box = acknowledge && h("input", {type:"checkbox", id:"ack", onchange:() => { ok.disabled = !box.checked; }});
        dialog.replaceChildren(h("h2", {id:"dialog-title"}, title), h("div.body", null, body,
            box && h("label.ack", {for:"ack"}, box, h("span", null, acknowledge)),
            input && h("div.phrase", null, h("label", {for:"phrase"}, QB.t(`계속하려면 “${phrase}”를 직접 입력하세요.`, `Type “${phrase}” to continue.`)), input)),
            h("div.foot", null, no, ok));
        let done = false;
        const finish = value => { if (done) return; done = true; if (input) input.value = ""; dialog.close(); dialog.replaceChildren(); resolve(value);
            if (back) document.querySelector(`[data-key="${CSS.escape(back)}"]`)?.focus(); };
        dialog.oncancel = e => { e.preventDefault(); finish(false); };
        dialog.showModal();
        no.focus();
    });
    // Copy without extra permissions; the page says only what it could confirm.
    QB.copy = async text => {
        try { await navigator.clipboard.writeText(text); return true; }
        catch {
            const area = h("textarea", {value:text, class:"offscreen", readonly:true});
            document.body.append(area); area.select();
            const ok = document.execCommand("copy"); area.remove(); return ok;
        }
    };
    QB.providerMark = provider => h("span.mark", {class:provider, title:QB.words.provider(provider)}, QB.icon(provider === "codex" ? "terminal" : "spark"), h("span.sr", null, QB.words.provider(provider)));
    // The differing part (tag) is a separate element that never shrinks.
    QB.name = (name, {full} = {}) => h("span.name", {title:[name.full, name.email].filter(Boolean).filter((x, i, a) => a.indexOf(x) === i).join("\n")},
        h("b", null, name.tail && !full ? [h("span.nhead", null, name.main.slice(0, -name.tail.length)), h("span.ntail", null, name.tail)] : (full && name.full) || name.main || QB.t("이름 없는 계정","Unnamed account")), name.tag && h("span.tag", null, name.tag));
    QB.nameText = name => [name.main || QB.t("이름 없는 계정","Unnamed account"), name.tag].filter(Boolean).join(" ");
})();
