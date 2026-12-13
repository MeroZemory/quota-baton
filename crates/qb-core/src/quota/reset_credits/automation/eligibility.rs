//! Conservative, pure authority and benefit checks for expiry automation.
use super::super::*;

fn date(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

fn scopes<'a>(inv: &'a ResetCreditInventory, id: &str) -> Option<Vec<&'a str>> {
    let facts = inv.claude.as_ref()?;
    let detail = facts.grants.iter().find(|g| g.id == id)?;
    if !matches!(
        detail.grant_type.as_deref(),
        Some("session" | "weekly" | "full")
    ) || detail.clears.is_empty()
    {
        return None;
    }
    let mut seen = BTreeSet::new();
    for scope in &detail.clears {
        let mapped = claude_reset_quota_window(scope)?;
        if !seen.insert(mapped) {
            return None;
        }
    }
    Some(seen.into_iter().collect())
}

pub(super) fn select(
    provider: Provider,
    inv: &ResetCreditInventory,
    now: DateTime<Utc>,
) -> Option<(&ResetCreditGrant, DateTime<Utc>)> {
    let grant = match provider {
        Provider::Codex => {
            if inv.claude.is_some()
                || inv.grants.iter().any(|g| {
                    g.status == ResetCreditStatus::Available
                        && g.reset_type != ResetCreditType::CodexRateLimits
                })
            {
                return None;
            }
            model::choose(inv, now).ok()?
        }
        Provider::Claude => {
            let facts = inv.claude.as_ref()?;
            let mut eligible = None;
            for detail in &facts.grants {
                if detail.resets_left == 0 {
                    continue;
                }
                // Unknown effects cannot silently disappear from consideration.
                scopes(inv, &detail.id)?;
                if let Ok(grant) = model::claude::choose(inv, Some(&detail.id), now) {
                    if eligible.is_some() {
                        return None;
                    }
                    eligible = Some(grant);
                }
            }
            eligible?
        }
    };
    let ResetCreditExpiry::At { at } = &grant.expires_at else {
        return None;
    };
    let expiry = date(at)?;
    (expiry > now).then_some((grant, expiry))
}

fn fresh(value: &Value, now: DateTime<Utc>) -> bool {
    value.as_str().and_then(date).is_some_and(|at| {
        at <= now && now.signed_duration_since(at) < chrono::Duration::seconds(PREVIEW_SECONDS)
    })
}

pub(super) fn benefit(
    provider: Provider,
    inv: &ResetCreditInventory,
    grant: &ResetCreditGrant,
    snapshot: &Value,
    expires: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<bool, ()> {
    let (selected, expiry) = select(provider, inv, now).ok_or(())?;
    if selected != grant || expiry != expires || !fresh(&snapshot["observed_at"], now) {
        return Err(());
    }
    let relevant = match provider {
        Provider::Codex => vec!["5h", "7d"],
        Provider::Claude => scopes(inv, &grant.id).ok_or(())?,
    };
    let windows = snapshot["windows"].as_array().ok_or(())?;
    let mut seen = BTreeSet::new();
    let mut useful = false;
    for window in windows {
        let name = window["name"].as_str().ok_or(())?;
        // Paid and unrelated model limits never establish a reset's benefit.
        if !relevant.contains(&name) {
            continue;
        }
        if !seen.insert(name) || !fresh(&window["observed_at"], now) {
            return Err(());
        }
        let used = window["used_pct"]
            .as_f64()
            .filter(|n| n.is_finite() && (0.0..=100.0).contains(n))
            .ok_or(())?;
        let reset = window["reset_at"].as_str().and_then(date).ok_or(())?;
        if reset <= now {
            return Err(());
        }
        useful |= used >= 5.0 && reset > expires;
    }
    if seen.is_empty()
        || (provider == Provider::Claude && relevant.iter().any(|name| !seen.contains(name)))
    {
        return Err(());
    }
    Ok(useful)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn now() -> DateTime<Utc> {
        date("2026-12-13T00:00:00Z").unwrap()
    }

    fn inventory() -> ResetCreditInventory {
        model::parse_details(
            &json!({"available_count": 1, "credits": [{
                "id": "first", "granted_at": "2026-12-12T00:00:00Z",
                "expires_at": "2026-12-13T00:05:00Z", "status": "available",
                "reset_type": "codex_rate_limits"
            }]}),
            now(),
        )
        .unwrap()
    }

    fn window(name: &str, used: f64, reset: &str) -> Value {
        json!({"name": name, "used_pct": used, "reset_at": reset, "observed_at": now()})
    }

    fn check(inv: &ResetCreditInventory, windows: Vec<Value>) -> Result<bool, ()> {
        let (grant, expiry) = select(Provider::Codex, inv, now()).unwrap();
        benefit(
            Provider::Codex,
            inv,
            grant,
            &json!({"windows": windows, "observed_at": now()}),
            expiry,
            now(),
        )
    }

    #[test]
    fn minimum_benefit_and_reset_boundaries() {
        let inv = inventory();
        for used in [0.0, 1.0, 4.99, 5.0, 100.0] {
            assert_eq!(
                check(&inv, vec![window("5h", used, "2026-12-13T00:05:01Z")]),
                Ok(used >= 5.0)
            );
        }
        for reset in ["2026-12-13T00:04:59Z", "2026-12-13T00:05:00Z"] {
            assert_eq!(check(&inv, vec![window("7d", 100.0, reset)]), Ok(false));
        }
    }

    #[test]
    fn irrelevant_usage_never_spends() {
        let inv = inventory();
        let unrelated = window("7d_sonnet", 100.0, "2026-12-14T00:00:00Z");
        assert_eq!(check(&inv, vec![unrelated.clone()]), Err(()));
        assert_eq!(
            check(
                &inv,
                vec![window("5h", 1.0, "2026-12-14T00:00:00Z"), unrelated]
            ),
            Ok(false)
        );
    }

    #[test]
    fn malformed_partial_and_duplicate_evidence_refuse() {
        let inv = inventory();
        let good = window("5h", 10.0, "2026-12-14T00:00:00Z");
        assert_eq!(check(&inv, vec![]), Err(()));
        assert_eq!(check(&inv, vec![good.clone(), good.clone()]), Err(()));
        for (field, invalid) in [
            ("used_pct", json!(-1)),
            ("used_pct", json!(101)),
            ("used_pct", Value::Null),
            ("reset_at", json!("bad")),
            ("observed_at", json!("2026-12-12T00:00:00Z")),
        ] {
            let mut bad = good.clone();
            bad[field] = invalid;
            assert_eq!(check(&inv, vec![bad.clone()]), Err(()));
            bad["name"] = json!("7d");
            assert_eq!(check(&inv, vec![good.clone(), bad]), Err(()));
        }
    }

    #[test]
    fn selection_requires_proven_dated_complete_inventory() {
        let mut inv = inventory();
        inv.grants[0].expires_at = ResetCreditExpiry::Never;
        assert!(select(Provider::Codex, &inv, now()).is_none());
        inv = inventory();
        inv.available_count = Some(2);
        assert!(select(Provider::Codex, &inv, now()).is_none());
        inv = inventory();
        inv.grants[0].reset_type = ResetCreditType::Unknown;
        assert!(select(Provider::Codex, &inv, now()).is_none());
        inv = inventory();
        inv.state = ResetCreditState::Stale;
        assert!(select(Provider::Codex, &inv, now()).is_none());
    }

    #[test]
    fn codex_preserves_native_earliest_selection_and_exact_binding() {
        let mut inv = inventory();
        let mut later = inv.grants[0].clone();
        later.id = "later".into();
        later.expires_at = ResetCreditExpiry::At {
            at: "2026-12-14T00:00:00Z".into(),
        };
        inv.grants.insert(0, later.clone());
        inv.available_count = Some(2);
        let (selected, expiry) = select(Provider::Codex, &inv, now()).unwrap();
        assert_eq!(selected.id, "first");
        let mut snapshot = json!({"observed_at": now(), "windows": [
            window("5h", 100.0, "2026-12-15T00:00:00Z")
        ]});
        assert_eq!(
            benefit(Provider::Codex, &inv, &later, &snapshot, expiry, now()),
            Err(())
        );
        snapshot["observed_at"] = json!("2026-12-12T23:59:00Z");
        assert_eq!(
            benefit(Provider::Codex, &inv, selected, &snapshot, expiry, now()),
            Err(())
        );
    }

    fn claude() -> ResetCreditInventory {
        model::claude::parse_details(
            &json!({"cedar_ember": {"eligible": true, "grants": [{
                "id": "session", "resets_left": 1, "type": "session", "usable_now": true,
                "ends_at": "2026-12-13T00:05:00Z", "clears": ["five_hour"]
            }]}}),
            now(),
        )
        .unwrap()
    }

    #[test]
    fn claude_requires_unambiguous_supported_scope_and_type() {
        let mut inv = claude();
        assert!(select(Provider::Claude, &inv, now()).is_some());
        let mut common = inv.grants[0].clone();
        common.id = "second".into();
        inv.grants.push(common);
        let facts = inv.claude.as_mut().unwrap();
        let mut detail = facts.grants[0].clone();
        detail.id = "second".into();
        facts.grants.push(detail);
        facts.next_grant_id = Some("session".into());
        assert!(select(Provider::Claude, &inv, now()).is_none());
        for scope in ["seven_day_omelette", "unknown", "five_hour"] {
            let mut inv = claude();
            inv.claude.as_mut().unwrap().grants[0]
                .clears
                .push(scope.into());
            assert!(select(Provider::Claude, &inv, now()).is_none());
        }
        let mut inv = claude();
        inv.claude.as_mut().unwrap().grants[0].grant_type = None;
        assert!(select(Provider::Claude, &inv, now()).is_none());
    }

    #[test]
    fn claude_benefit_requires_all_cleared_scopes_and_ignores_unrelated_usage() {
        let mut inv = claude();
        let run = |inv: &ResetCreditInventory, windows: Vec<Value>| {
            let (g, expiry) = select(Provider::Claude, inv, now()).unwrap();
            benefit(
                Provider::Claude,
                inv,
                g,
                &json!({"windows": windows, "observed_at": now()}),
                expiry,
                now(),
            )
        };
        let low = window("5h", 1.0, "2026-12-14T00:00:00Z");
        let high = window("7d", 100.0, "2026-12-14T00:00:00Z");
        assert_eq!(run(&inv, vec![low.clone(), high.clone()]), Ok(false));
        inv.claude.as_mut().unwrap().grants[0]
            .clears
            .push("seven_day".into());
        assert_eq!(run(&inv, vec![low.clone()]), Err(()));
        assert_eq!(run(&inv, vec![low, high]), Ok(true));
    }
}
