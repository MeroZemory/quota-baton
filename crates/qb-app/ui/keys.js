"use strict";
// Claude API keys: paid per use, only when no subscription can serve a request.
(() => {
    const {t, h, icon, button, fmt} = QB;
    const names = () => ({daily:t("하루 한도","Daily limit"), total:t("총액 한도","Total limit"), rolling_5h:t("최근 5시간 한도","Last 5 hours"), rolling_7d:t("최근 7일 한도","Last 7 days"),
        per_session:t("대화당 한도","Per conversation"), per_request:t("요청당 한도","Per request")});
    QB.keyState = k => k.quarantined ? [t("사용 차단됨","Blocked"),"bad"] : k.in_flight ? [t("유료 요청 처리 중","Paid request running"),"warn"] : !k.enabled ? [k.verified ? t("꺼짐","Off") : t("꺼짐 · 확인 전","Off · not verified"),"off"]
        : k.caps?.expires_at && k.caps.expires_at * 1000 <= QB.now() ? [t("사용 기간 끝남","Expired"),"warn"]
        : k.effective_daily && k.daily_spent >= k.effective_daily ? [t("하루 한도 도달","Daily limit reached"),"warn"] : [t("켜짐","On"),"use"];
    const local = s => { const d = new Date(s * 1000); return new Date(+d - d.getTimezoneOffset() * 60000).toISOString().slice(0, 16); };
    const start = k => ({label:k?.label || "", secret:"", expires_at:k?.caps?.expires_at ? local(k.caps.expires_at) : "", ...Object.fromEntries(Object.keys(names()).map(c => [c, QB.decimal(k?.caps?.[c])]))});
    const extract = text => {
        if (/sk-ant-(?:admin|oat)/.test(text)) return null;
        const found = [...new Set(text.match(/sk-ant-[A-Za-z0-9_-]{20,}/g) || [])];
        return found.length === 1 ? found[0] : null;
    };
    // The key itself is never kept in a draft that survives leaving the page.
    const form = k => {
        const key = `key:${k?.id || "new"}`;
        const value = {...start(k), ...QB.drafts.get(key)};
        const error = h("p.error", {role:"alert", hidden:true});
        const fail = (text, id) => { error.textContent = text; error.hidden = false; document.getElementById(id)?.focus(); };
        const bar = h("div.savebar", {hidden:!!k && !QB.drafts.has(key)});
        // Typing or reading a key counts as unsaved input; only the fact is remembered, not the key.
        const set = (name, v) => { value[name] = v; QB.drafts.set(key, {...value, secret:""}); bar.hidden = false; error.hidden = true; };
        const cap = (name, note) => QB.row(h("label", {for:`cap-${name}`}, names()[name]), h("span.unit.money", null, h("span", {"aria-hidden":"true"}, "$"), h("input", {id:`cap-${name}`, "data-key":`cap-${name}`, inputmode:"decimal", autocomplete:"off", value:value[name],
            placeholder:t("없음","None"), oninput:e => set(name, e.target.value)})), note);
        const caps = () => {
            const out = {};
            for (const name of Object.keys(names())) {
                if (!value[name].trim()) continue;
                const micros = QB.micros(value[name]);
                if (micros === null) { fail(t(`${names()[name]}: 0보다 큰 금액을 넣으세요. 소수점 아래 여섯 자리까지 됩니다.`, `${names()[name]}: enter an amount above 0, with up to six decimals.`), `cap-${name}`); return null; }
                out[name] = micros;
            }
            if (value.expires_at) {
                // The field shows minutes; an end time left as it was keeps its seconds.
                const was = k?.caps?.expires_at;
                const s = was && value.expires_at === local(was) ? was : Math.floor(new Date(value.expires_at) / 1000);
                if (!(s * 1000 > QB.now())) { fail(t("앞으로의 시각을 넣으세요.", "Choose a future time."), "cap-expires"); return null; }
                out.expires_at = s;
            }
            return out;
        };
        const consent = (limits, title, confirm, peers) => QB.ask({title, confirm, danger:true, acknowledge:t("이해했습니다","I understand"), body:[
            h("p.target", null, k ? k.label : value.label),
            h("dl.facts", null, Object.entries(names()).filter(([c]) => limits[c] || k?.caps?.[c]).map(([c, text]) => [h("dt", null, text), h("dd", null, k?.caps?.[c] && k.caps[c] !== limits[c] ? `${QB.money(k.caps[c])} → ` : "", limits[c] ? QB.money(limits[c]) : t("한도 없앰","Limit removed"))]),
                (limits.expires_at || k?.caps?.expires_at) && [h("dt", null, t("사용 끝","Stops at")), h("dd", null, k?.caps?.expires_at && k.caps.expires_at !== limits.expires_at ? `${fmt.whenLong(k.caps.expires_at * 1000)} → ` : "", limits.expires_at ? fmt.whenLong(limits.expires_at * 1000) : t("기한 없앰","End time removed"))]),
            peers && h("p", null, t("이 키는 계속 꺼져 있습니다. 켜져 있는 다른 키가 바뀐 한도까지 쓸 수 있습니다.", "This key stays off. Other keys that are on can spend up to the changed limits.")),
            k?.shared_active && h("p.warnbox", null, t("같은 조직에서 켜진 다른 키의 하루·총액 한도도 함께 바뀔 수 있습니다.", "The daily and total limits of other keys that are on in this organization may change too.")),
            h("p", null, t("구독으로 처리할 수 없을 때만 하던 대화와 새 대화에 유료 API를 씁니다. 하던 대화는 앞의 내용을 다시 보내는 비용도 듭니다.", "The paid API is used only when no subscription can serve a request. Current conversations also pay to resend their earlier context.")),
            h("p", null, t("예: Opus 5.5에서 입력 20만 토큰을 1시간 캐시에 쓰면 약 $1.60입니다. 출력 비용은 따로입니다.", "Example: writing 200,000 input tokens to a one-hour cache on Opus 5.5 is about $1.60. Output is extra.")),
            h("p.warnbox", null, t("예상 비용으로 막습니다. 실제 청구액은 다를 수 있습니다.", "Limits use estimated cost. The actual bill may differ."))]});
        const submit = async turnOn => {
            const limits = caps();
            if (!limits) return;
            if (!limits.daily) return fail(t("하루 한도를 넣으세요. 끈 채로 두어도 필요합니다.", "Enter a daily limit. It is needed even while the key is off."), "cap-daily");
            if (!k) {
                if (!value.label.trim() || [...value.label].length > 80 || /sk-ant-/i.test(value.label)) return fail(t("키 내용이 아닌, 구분할 이름을 80자 안으로 넣으세요.", "Enter a name up to 80 characters, not the key itself."), "key-label");
                const secret = extract(value.secret);
                if (!secret) return fail(QB.errorText("invalid_key"), "key-secret");
                if (turnOn && !await consent(limits, t("유료 API 사용을 켤까요?","Allow paid API use?"), t("유료 사용 켜기","Allow paid use"))) return;
                const ok = await QB.run("key_add", {label:value.label.trim(), secret, caps:limits, enable:turnOn, accept_paid:turnOn || undefined}, t("키를 등록했습니다.", "The key was added."));
                if (ok) { value.secret = ""; QB.drafts.delete(key); QB.go({page:"accounts", key:ok.state.keys.at(-1).id}, true); }
                return;
            }
            if ((turnOn || k.enabled || k.shared_active) && !await consent(limits, turnOn && !k.enabled ? t("유료 API 사용을 켤까요?","Allow paid API use?") : t("유료 사용 한도를 바꿀까요?","Change paid limits?"), turnOn && !k.enabled ? t("유료 사용 켜기","Allow paid use") : t("한도 바꾸기","Change limits"), !turnOn && !k.enabled)) return;
            if (await QB.run(turnOn && !k.enabled ? "key_enable" : "key_caps", {id:k.id, caps:limits, accept_paid:turnOn || k.enabled || k.shared_active || undefined}, t("저장했습니다.", "Saved."), {draft:key})) { QB.drafts.delete(key); QB.redraw(); }
        };
        form.enable = () => submit(true);
        bar.append(h("span", null, k ? t("저장하지 않은 변경","Unsaved change") : ""), button(t("취소","Cancel"), () => { QB.drafts.delete(key); k ? QB.redraw() : QB.go({page:"accounts"}, true); }, {key:"key:cancel"}),
            !k && button(t("등록하고 켜기…","Add and turn on…"), () => submit(true), {key:"key:addon"}), button(k ? t("한도 저장","Save limits") : t("꺼진 상태로 등록","Add, turned off"), () => submit(false), {kind:"primary", key:"key:save"}));
        const pick = h("input", {type:"file", hidden:true, onchange:async e => {
            const file = e.target.files[0];
            if (!file) return;
            if (file.size > 65536) return fail(t("64KB 이하 파일을 고르세요.", "Choose a file up to 64 KB."), "key-secret");
            const found = extract(await file.text());
            if (!found) return fail(QB.errorText("invalid_key"), "key-secret");
            document.getElementById("key-secret").value = found; set("secret", found);
        }});
        return h("div", null,
            !k && QB.section([icon("key"), t("키", "Key")],
                QB.row(h("label", {for:"key-label"}, t("이름","Name")), h("input.text", {id:"key-label", "data-key":"key-label", autocomplete:"off", spellcheck:"false", value:value.label, oninput:e => set("label", e.target.value)})),
                QB.row(h("label", {for:"key-secret"}, t("Claude API 키","Claude API key")), h("div.inline", null, h("input.text", {id:"key-secret", "data-key":"key-secret", type:"password", autocomplete:"off", spellcheck:"false", oninput:e => set("secret", e.target.value)}), button(t("파일에서 읽기","Read from file"), () => pick.click()), pick),
                    t("붙여넣거나 키 한 개가 든 파일을 고르세요. 저장 뒤에는 다시 보여 주지 않습니다.", "Paste it or choose a file with one key. It is never shown again after saving."))),
            QB.section([icon("shield"), t("지출 한도", "Spending limits")],
                cap("daily", t("꼭 필요합니다. 이 PC 시각으로 자정에 새로 셉니다.", "Required. Starts over at midnight on this PC.")), cap("total"),
                h("details", {open:["rolling_5h","rolling_7d","per_session","per_request","expires_at"].some(c => value[c]), "data-key":"key:more"}, h("summary", null, t("더 세밀한 한도와 사용 기간", "Finer limits and end time")),
                    cap("rolling_5h"), cap("rolling_7d"), cap("per_session"), cap("per_request"),
                    QB.row(h("label", {for:"cap-expires"}, t("이 시각까지만 사용","Stop using at")), h("input.text", {id:"cap-expires", "data-key":"cap-expires", type:"datetime-local", value:value.expires_at, oninput:e => set("expires_at", e.target.value)}))),
                h("p.note", null, t("같은 조직의 키가 여럿이면 가장 낮은 하루·총액 한도를 함께 씁니다. Claude Console의 지출 한도도 확인하세요.", "Keys of one organization share the lowest daily and total limits. Check the spending limit in Claude Console too."))),
            k?.shared_active && h("p.warnbox", null, t("이 조직에 켜진 다른 키가 있습니다. 하루·총액 한도를 바꾸면 그 키가 쓸 수 있는 금액도 달라집니다.", "Another key of this organization is on. Changing the daily or total limit also changes what that key can spend.")),
            error, bar);
    };
    QB.keyPanel = k => {
        const [text, kind] = QB.keyState(k);
        const body = form(k);
        const enable = form.enable;
        const recover = async () => {
            if (await QB.ask({title:t("이 조직의 차단을 풀까요?", "Clear the block for this organization?"), confirm:t("차단 해제","Clear block"), danger:true, acknowledge:t("Anthropic에서 결제와 키 상태를 확인했습니다","I checked billing and the key at Anthropic"),
                body:[h("p", null, t("과금 없이 거절된 것으로 확인된 요청만 풀 수 있습니다.", "Only a request confirmed as refused without charge can be cleared.")), h("p", null, t("풀면 같은 조직의 모든 키가 꺼집니다. 다시 쓰려면 키마다 켜세요.", "All keys of this organization are then off. Turn each one on again to use it."))]})) QB.run("key_recover", {id:k.id, acknowledge:true}, t("차단을 풀었습니다. 키는 꺼진 상태입니다.", "The block was cleared. The key stays off."));
        };
        return [h("header.dhead", null, h("div.dtitle", null, h("span.mark.claude", {title:t("Claude API 키","Claude API key")}, icon("key"), h("span.sr", null, t("Claude API 키","Claude API key"))), h("h1", {tabindex:"-1", id:"detail-title"}, k.label), h("span.chip", {class:kind}, text)),
                h("p.ids", null, h("span.mono", null, k.id), h("span", null, k.verified ? t("조직 확인됨","Organization verified") : t("조직 확인 전","Organization not verified"))),
                h("div.story", null, h("div", null, h("p.brief", null, h("b", null, k.enabled ? t("구독이 안 될 때만 사용", "Used only when no subscription can serve") : t("꺼져 있어 비용 없음", "Off, costs nothing"))),
                    h("p.step", null, icon(k.enabled ? "stop" : k.verified ? "power" : "key"), k.enabled ? t("하루 한도에 닿으면 다음 요청부터 멈춤", "Stops from the next request at the daily limit") : k.verified ? k.caps?.daily ? t(`켜면 하루 ${QB.money(k.caps.daily)}까지 씀`, `Spends up to ${QB.money(k.caps.daily)} a day once on`) : t("하루 한도를 넣으면 켤 수 있음", "Needs a daily limit to turn on") : t("키를 확인하면 켤 수 있음", "Verify the key to turn it on"))),
                    k.enabled ? button(t("끄기","Turn off"), () => QB.run("key_disable", {id:k.id}, t("키를 껐습니다. 이미 보낸 요청은 취소되지 않습니다.", "The key is off. A request already sent is not cancelled.")), {key:"main", icon:"power", live:true})
                    : k.quarantined ? button(t("차단 해제…","Clear block…"), recover, {key:"main"}) : k.verified ? button(t("켜기…","Turn on…"), enable, {key:"main", icon:"power", kind:"primary"})
                    : button(t("키 확인","Verify key"), () => QB.run("key_verify", {id:k.id}, t("키를 확인했습니다.", "The key was verified.")), {key:"main", kind:"primary"}))),
            k.daily_spent !== null && QB.section([icon("wallet"), t("지출 (추정)", "Spend (estimate)")],
                QB.row([icon("clock"), t("오늘", "Today")], h("span", null, h("b", null, QB.money(k.daily_spent)), k.effective_daily ? ` / ${QB.money(k.effective_daily)}` : ""), t("같은 조직의 키를 모두 더한 값입니다. 진행 중인 요청의 예약액은 포함하고, 다른 앱에서 쓴 돈은 뺍니다.", "Adds up every key of the organization, including amounts reserved for running requests. Spend in other apps is not counted.")),
                (k.effective_daily !== k.caps?.daily || k.effective_total !== k.caps?.total) && QB.row([icon("shield"), t("실제로 적용되는 한도", "Limits in effect")], h("span", null, t(`하루 ${QB.money(k.effective_daily)} · 총액 ${QB.money(k.effective_total)}`, `${QB.money(k.effective_daily)} a day · ${QB.money(k.effective_total)} total`)), t("같은 조직의 키 가운데 가장 낮은 한도입니다.", "The lowest limits among this organization’s keys."))),
            body,
            k.verified && h("div.inline.end", null, button(t("키 다시 확인","Verify again"), () => QB.run("key_verify", {id:k.id}, t("키를 확인했습니다.", "The key was verified.")), {key:"key:verify"}), h("small.muted", null, t("모델 목록으로 확인합니다. 잔액은 알 수 없습니다.", "Checked with the model list. The balance is not available.")))];
    };
    QB.newKeyPanel = () => [h("header.dhead", null, h("div.dtitle", null, h("h1", {tabindex:"-1", id:"detail-title"}, t("Claude API 키 추가","Add a Claude API key"))),
        h("p.note", null, t("구독으로 처리할 수 없을 때만 쓰고, 쓴 만큼 요금이 나옵니다. 꺼진 상태로 등록할 수 있습니다.", "Used only when no subscription can serve a request, and billed per use. It can be added turned off."))), form(null)];
})();
