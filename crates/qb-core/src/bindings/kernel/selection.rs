//! Raw selection read set. These values contain no mutation capabilities.
//! Archive persistence must use the audited projection, not these native types.
use super::selection_metrics::MetricInputs;
use super::{CandidateInput, permit::MovementInput, selection_affinity::AffinityInput};
use crate::accounts::Provider;
pub use crate::routing::selection_inputs::SelectionPolicyInput;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreferenceInput {
    pub account: Option<String>,
    pub coverage: Option<BTreeSet<String>>,
    pub model_move: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RootHintInput {
    pub provider: Provider,
    pub key: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaunchInput {
    pub policy_key: String,
    pub idle_placement: bool,
}

/// Selection's return check does not prune or advance the breaker clock.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectionReturnInput {
    pub last_now: Option<DateTime<Utc>>,
    pub history: Vec<MovementInput>,
    pub target_observation_age_ns: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectionEntry {
    Ordered,
    ReturnGuard,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SelectionChoice {
    Selected { account: String },
    Hold { until: DateTime<Utc> },
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectionLabel {
    New,
    Forced,
    Inherited,
    MarkWait,
    ColdRebalance,
    Overload,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectionEvidence {
    pub kind: SelectionLabel,
    pub key: String,
    pub from: String,
    pub to: String,
    pub model: Option<String>,
    pub at: DateTime<Utc>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectionDecision {
    pub choice: SelectionChoice,
    pub label: SelectionLabel,
    pub rebalance: Option<SelectionEvidence>,
    pub sole_target: Option<super::permit::SoleTargetInput>,
    /// Observed native source for a proposal; equal destination means retention.
    pub budget_source: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoldDiagnostic {
    pub account: String,
    pub reason: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectionEvaluation {
    pub decision: SelectionDecision,
    /// The native shell emits diagnostics; evaluation itself performs no I/O.
    pub diagnostics: Vec<HoldDiagnostic>,
    /// Rejections observed at executed gates; separate from reset-hold logging.
    pub rejections: Vec<(String, &'static str)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectionInputError {
    MissingSelection,
    AccountOrder,
    PolicyScope,
    MissingPool,
    MissingReturnHistory,
    MissingCapacityFacts,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectionInputs {
    pub entry: SelectionEntry,
    pub provider: Provider,
    pub parent: Option<String>,
    pub pinned: Option<String>,
    pub hold_allowed: bool,
    pub preference: Option<PreferenceInput>,
    pub root_hint: Option<RootHintInput>,
    /// Actual supplied destination order, before any ranking or admission.
    pub candidates: Vec<CandidateInput>,
    /// Full health-owner evidence is distinct from filtered destinations.
    pub source_accounts: Vec<CandidateInput>,
    /// Native lexical order is an identity relation, not an eligibility score.
    /// Re-sorting opaque IDs on replay would change deterministic tie breaks.
    pub account_order: Vec<String>,
    pub affinity: AffinityInput,
    pub metrics: MetricInputs,
    pub policy: SelectionPolicyInput,
    pub launches: BTreeMap<String, LaunchInput>,
    pub launch_aliases: BTreeSet<String>,
    pub unknown_cost: BTreeSet<String>,
    pub last_request_bytes: BTreeMap<String, u64>,
    pub outside_unknown: bool,
    pub outside_used: BTreeSet<String>,
    pub entitled_targets: Option<BTreeSet<String>>,
    pub return_guard: Option<SelectionReturnInput>,
}

/// Entry identity is native caller metadata. All eligibility and ranking reads
/// below are from this supplied transaction, including the distinct source set.
pub fn select(inputs: &DecisionInputs) -> Result<SelectionEvaluation, SelectionInputError> {
    select_with_shadow(inputs, None)
}

pub(in crate::bindings) struct RunwayComparison<'a> {
    pub(in crate::bindings) runway: &'a BTreeMap<String, bool>,
    pub(in crate::bindings) comparable: std::cell::Cell<bool>,
}

pub(in crate::bindings) fn select_with_shadow(
    inputs: &DecisionInputs,
    shadow: Option<&RunwayComparison<'_>>,
) -> Result<SelectionEvaluation, SelectionInputError> {
    let s = inputs
        .selection
        .as_deref()
        .ok_or(SelectionInputError::MissingSelection)?;
    let unique: BTreeSet<_> = s.account_order.iter().collect();
    if s.metrics.capacity.is_none() {
        return Err(SelectionInputError::MissingCapacityFacts);
    }
    if unique.len() != s.account_order.len()
        || s.candidates
            .iter()
            .any(|row| !unique.contains(&row.account.id))
    {
        return Err(SelectionInputError::AccountOrder);
    }
    if s.policy.scope.key.as_deref() != policy_key(inputs) {
        return Err(SelectionInputError::PolicyScope);
    }
    if s.candidates
        .iter()
        .any(|row| !s.policy.target_pools.contains_key(&row.account.id))
    {
        return Err(SelectionInputError::MissingPool);
    }
    if s.entry == SelectionEntry::ReturnGuard && s.return_guard.is_none() {
        return Err(SelectionInputError::MissingReturnHistory);
    }
    let mut selected = select_ordered(inputs, &s.candidates, shadow);
    if s.entry == SelectionEntry::Ordered {
        return Ok(selected);
    }
    let SelectionChoice::Selected { account } = &selected.decision.choice else {
        return Ok(selected);
    };
    let Some(from) = rebind_budget_source(inputs, account) else {
        return Ok(selected);
    };
    let Some(source_row) = s.source_accounts.iter().find(|row| row.account.id == from) else {
        return Ok(selected);
    };
    if !unusable(inputs, source_row) {
        return Ok(selected);
    }
    let mut viable: BTreeSet<_> = s
        .source_accounts
        .iter()
        .filter(|row| {
            row.account.id != from
                && row.account.provider == s.provider
                && !row.account.drain
                && effective_for(inputs, row, inputs.model.as_deref())
                    .eligible_at(inputs.model.as_deref(), inputs.now)
                && row
                    .account
                    .reserve_eligible_at(row.quota.as_ref(), inputs.now)
                && s.entitled_targets
                    .as_ref()
                    .is_none_or(|ids| ids.contains(&row.account.id))
                && s.policy.permits_dispatch(&row.account.id)
        })
        .map(|row| row.account.id.as_str())
        .collect();
    // Same tiers as select_ranked: an outside-used account is a destination
    // only while no unmarked one can serve.
    if viable.iter().any(|id| !s.outside_used.contains(*id)) {
        viable.retain(|id| !s.outside_used.contains(*id));
    }
    if viable.len() == 1 && viable.contains(account.as_str()) {
        selected.decision.sole_target = Some(super::permit::SoleTargetInput {
            from,
            to: account.clone(),
            model: inputs.model.clone(),
            at: inputs.now,
        });
        return Ok(selected);
    }
    let alternatives: Vec<_> = s
        .candidates
        .iter()
        .filter(|row| viable.contains(row.account.id.as_str()))
        .filter(|row| !return_blocked(inputs, row))
        .cloned()
        .collect();
    let selected_blocked = s
        .candidates
        .iter()
        .find(|row| row.account.id == *account)
        .is_some_and(|row| return_blocked(inputs, row));
    if selected_blocked && !alternatives.is_empty() {
        selected.rejections.push((account.clone(), "return_guard"));
        if let Some(shadow) = shadow {
            shadow.comparable.set(false);
        }
        let mut alternative = select_ordered(inputs, &alternatives, shadow);
        selected.diagnostics.append(&mut alternative.diagnostics);
        alternative.diagnostics = selected.diagnostics;
        selected.rejections.append(&mut alternative.rejections);
        alternative.rejections = selected.rejections;
        return Ok(alternative);
    }
    Ok(selected)
}

/// D41: a source blocked only by its C7.5 reserve is as unusable to the group
/// as a health block.
fn unusable(inputs: &DecisionInputs, row: &CandidateInput) -> bool {
    let model = inputs.model.as_deref();
    let account = effective_for(inputs, row, model);
    let accepted = super::accepted_in(inputs, &row.account.id);
    crate::accounts::health::UnusableEvidence::observe(&account, model, accepted, inputs.now)
        .is_some()
        || crate::accounts::health::ReserveBlockedEvidence::observe(
            &account,
            row.quota.as_ref(),
            model,
            accepted,
            inputs.now,
        )
        .is_some()
}

/// D30 amendment 1: every supplied observation of the source says it cannot
/// serve, or the full account evidence no longer holds it (a deleted account).
/// Without that evidence a missing source was only filtered, for example by a
/// retry, and is not a stopped session. Moving still needs its own proof.
fn source_stopped(inputs: &DecisionInputs, source: &str) -> bool {
    let s = inputs.selection.as_deref().expect("selection context");
    let mut rows = s
        .candidates
        .iter()
        .chain(&s.source_accounts)
        .filter(|row| row.account.id == source)
        .peekable();
    if rows.peek().is_none() {
        return !s.source_accounts.is_empty();
    }
    rows.all(|row| unusable(inputs, row))
}

fn return_blocked(inputs: &DecisionInputs, row: &CandidateInput) -> bool {
    let s = inputs.selection.as_deref().expect("selection context");
    let guard = s.return_guard.as_ref().expect("validated return history");
    let now = guard
        .last_now
        .map_or(inputs.now, |last| inputs.now.max(last));
    let facts = super::candidate_facts(inputs, row, inputs.model.as_deref());
    // semantic_evidence intentionally projects the same effective account. Its
    // helper has no clock or metadata owner access.
    let evidence = super::semantic_evidence(&facts, Some(&row.account.id));
    guard
        .history
        .iter()
        .rev()
        .find(|movement| {
            movement.from == row.account.id && movement.at + chrono::Duration::minutes(30) > now
        })
        .is_some_and(|left| {
            left.departure_evidence == 0
                || evidence == 0
                || left.departure_evidence == evidence
                || guard
                    .target_observation_age_ns
                    .is_none_or(|age| age >= left.committed_age_ns)
        })
}

pub(crate) fn rebind_budget_source(inputs: &DecisionInputs, to: &str) -> Option<String> {
    let s = inputs.selection.as_deref().expect("selection context");
    let key = inputs.key.as_deref();
    let physical = key
        .and_then(|key| s.affinity.groups.get(group(key)))
        .map(|entry| entry.account.clone())
        .or_else(|| key.and_then(|_| s.policy.plan().anchor))
        .or_else(|| {
            key.is_none()
                .then(|| inputs.sticky.get(s.provider.as_str()).cloned())
                .flatten()
        });
    if physical.as_deref() != Some(to) {
        return physical;
    }
    s.policy.plan().anchor.or(physical)
}

fn select_ordered(
    inputs: &DecisionInputs,
    candidates: &[CandidateInput],
    shadow: Option<&RunwayComparison<'_>>,
) -> SelectionEvaluation {
    let s = inputs.selection.as_deref().expect("selection context");
    let key = inputs.key.as_deref();
    let (plan, policy_exists) = if s.root_hint.is_some() {
        s.policy.placement_plan()
    } else {
        (s.policy.plan(), true)
    };
    let hinted_account = s.root_hint.as_ref().and_then(|hint| {
        let key = key?;
        let root = group(key);
        if s.parent.is_some()
            || s.pinned.is_some()
            || s.preference.as_ref().is_some_and(|p| p.model_move)
            || policy_exists
            || plan.anchor.is_some()
            || plan.project.is_some()
            || s.affinity.groups.contains_key(root)
            || s.affinity.bindings.contains_key(key)
            || s.launches.contains_key(root)
            || s.affinity.launch_anchors.contains_key(root)
            || s.affinity.launch_anchors.contains_key(key)
            || s.launch_aliases.contains(root)
            || s.launch_aliases.contains(key)
            || s.affinity.launch_retention.contains_key(root)
            || s.affinity.active.contains(root)
            || s.affinity.pins.contains(root)
            || hint.provider != s.provider
        {
            return None;
        }
        affinity::retained_binding(inputs, &hint.key).map(|binding| binding.account.as_str())
    });
    let mut diagnostics = Vec::new();
    let mut rejections = Vec::new();
    let (choice, label) = select_ranked(
        inputs,
        candidates,
        &plan,
        hinted_account,
        &mut diagnostics,
        &mut rejections,
        shadow,
    );
    let rebalance = if matches!(
        label,
        SelectionLabel::ColdRebalance | SelectionLabel::Overload
    ) {
        match (&choice, key) {
            (SelectionChoice::Selected { account }, Some(key)) => plan
                .anchor
                .clone()
                .or_else(|| {
                    affinity::retained_binding(inputs, key).map(|binding| binding.account.clone())
                })
                .filter(|from| from != account)
                .map(|from| SelectionEvidence {
                    kind: label,
                    key: group(key).to_owned(),
                    from,
                    to: account.clone(),
                    model: inputs.model.clone(),
                    at: inputs.now,
                }),
            _ => None,
        }
    } else {
        None
    };
    let budget_source = match &choice {
        SelectionChoice::Selected { account } => rebind_budget_source(inputs, account),
        _ => None,
    };
    SelectionEvaluation {
        decision: SelectionDecision {
            choice,
            label,
            rebalance,
            sole_target: None,
            budget_source,
        },
        diagnostics,
        rejections,
    }
}

fn prefer<T>(pool: &mut Vec<(&CandidateInput, T)>, preference: Option<&PreferenceInput>) {
    let Some(preference) = preference else { return };
    if let Some(coverage) = &preference.coverage
        && pool
            .iter()
            .any(|(row, _)| coverage.contains(&row.account.id))
    {
        pool.retain(|(row, _)| coverage.contains(&row.account.id));
    }
    if let Some(account) = preference.account.as_deref()
        && pool.iter().any(|(row, _)| row.account.id == account)
    {
        pool.retain(|(row, _)| row.account.id == account);
    }
}

fn prefer_root_hint<T>(pool: &mut Vec<(&CandidateInput, T)>, account: Option<&str>) {
    if let Some(account) = account
        && pool.iter().any(|(row, _)| row.account.id == account)
    {
        pool.retain(|(row, _)| row.account.id == account);
    }
}

fn prefer_pacing_and_evidence(
    pool: &mut Vec<(&CandidateInput, &m::Metrics)>,
    inputs: &DecisionInputs,
    rejections: &mut Vec<(String, &'static str)>,
) {
    let s = inputs.selection.as_deref().expect("selection context");
    if pool.iter().any(|(row, _)| {
        !s.metrics
            .pacing
            .get(&row.account.id)
            .copied()
            .unwrap_or(false)
    }) {
        pool.retain(|(row, _)| {
            let allowed = !s
                .metrics
                .pacing
                .get(&row.account.id)
                .copied()
                .unwrap_or(false);
            if !allowed {
                rejections.push((row.account.id.clone(), "placement_pacing"));
            }
            allowed
        });
    }
    if pool
        .iter()
        .any(|(row, _)| !m::placement_capped_for(inputs, row).expect("selection context"))
    {
        pool.retain(|(row, _)| {
            let allowed = !m::placement_capped_for(inputs, row).expect("selection context");
            if !allowed {
                rejections.push((row.account.id.clone(), "placement_cap"));
            }
            allowed
        });
    } else if let Some(minimum) = pool
        .iter()
        .map(|(row, _)| {
            m::placement_evidence_for(inputs, row)
                .expect("selection context")
                .1
        })
        .min()
    {
        pool.retain(|(row, _)| {
            let allowed = m::placement_evidence_for(inputs, row)
                .expect("selection context")
                .1
                == minimum;
            if !allowed {
                rejections.push((row.account.id.clone(), "placement_evidence_partition"));
            }
            allowed
        });
    }
}

use super::{DecisionInputs, group, selection_affinity as affinity, selection_metrics as m};
use crate::accounts::{Account, Health, HealthReason, UserState};
use std::time::Duration;

fn effective_for(inputs: &DecisionInputs, row: &CandidateInput, model: Option<&str>) -> Account {
    let facts = super::candidate_facts(inputs, row, model);
    super::effective_account(&facts, &row.account.id).expect("provided raw candidate")
}
fn policy_key(inputs: &DecisionInputs) -> Option<&str> {
    let s = inputs.selection.as_deref()?;
    inputs.key.as_deref().map(|key| {
        s.launches
            .get(group(key))
            .map_or(key, |launch| launch.policy_key.as_str())
    })
}
fn account_cmp(inputs: &DecisionInputs, a: &str, b: &str) -> std::cmp::Ordering {
    let order = &inputs
        .selection
        .as_deref()
        .expect("selection context")
        .account_order;
    let at = |id: &str| {
        order
            .iter()
            .position(|entry| entry == id)
            .expect("validated native account order")
    };
    at(a).cmp(&at(b))
}
fn idle(now: DateTime<Utc>, last: DateTime<Utc>) -> u64 {
    (now - last).num_seconds().max(0) as u64
}
fn protected(inputs: &DecisionInputs, key: &str) -> bool {
    let affinity = &inputs
        .selection
        .as_deref()
        .expect("selection context")
        .affinity;
    affinity.active.contains(key) || affinity.pins.contains(key)
}
fn select_ranked(
    inputs: &DecisionInputs,
    candidates: &[CandidateInput],
    plan: &crate::routing::Plan,
    hinted_account: Option<&str>,
    diagnostics: &mut Vec<HoldDiagnostic>,
    rejections: &mut Vec<(String, &'static str)>,
    shadow: Option<&RunwayComparison<'_>>,
) -> (SelectionChoice, SelectionLabel) {
    let s = inputs.selection.as_deref().expect("selection context");
    let provider = s.provider;
    let key = inputs.key.as_deref();
    let parent = s.parent.as_deref();
    let model = inputs.model.as_deref();
    let pinned = s.pinned.as_deref();
    let now = inputs.now;
    let hold_allowed = s.hold_allowed;
    let preference = s.preference.as_ref();

    let model_move = preference.is_some_and(|p| p.model_move);
    let strict_anchor = plan.anchor.clone().or_else(|| {
        key.and_then(|k| affinity::retained_binding(inputs, k))
            .map(|b| b.account.clone())
    });
    let source = affinity::protected_source(inputs, key, plan.anchor.as_deref());
    let outside_unknown = s.outside_unknown || inputs.outside_failure;
    let mut entries: Vec<_> = candidates
        .iter()
        .filter(|c| c.account.provider == provider)
        .filter_map(|c| {
            let allowed = model_move
                || plan.settings.mode != crate::routing::Mode::Strict
                || strict_anchor
                    .as_ref()
                    .is_none_or(|anchor| anchor == &c.account.id);
            if !allowed {
                rejections.push((c.account.id.clone(), "strict_anchor"));
                return None;
            }
            let health_eligible = effective_for(inputs, c, model).eligible_at(model, now);
            let eligible = health_eligible && c.account.reserve_eligible_at(c.quota.as_ref(), now);
            if !eligible {
                let gate = match c.account.user_state {
                    UserState::Disabled => "disabled",
                    UserState::Paused => "paused",
                    _ if matches!(c.account.health, Health::NeedsRelogin { .. }) => "needs_relogin",
                    // D41: name the C7.5 reserve instead of a generic hold.
                    _ if health_eligible => "reserve",
                    _ => "runtime_eligibility_or_cooling",
                };
                rejections.push((c.account.id.clone(), gate));
            }
            let eligible = eligible && {
                let allowed = !c.account.drain || super::accepted_in(inputs, &c.account.id);
                if !allowed {
                    rejections.push((c.account.id.clone(), "drain"));
                }
                allowed
            };
            Some((c, eligible))
        })
        .collect();
    if let Some(source) = source
        .as_deref()
        .filter(|source| !source_stopped(inputs, source))
    {
        // Outside use never displaces a source that can still serve. It only
        // vetoes destinations, including forced moves and explicit preferences.
        for (candidate, eligible) in &mut entries {
            let id = &candidate.account.id;
            let gate = if id == source {
                None
            } else if s.outside_used.contains(id) {
                Some("outside_use_destination")
            } else {
                outside_unknown.then_some("outside_use_state_unknown")
            };
            if let Some(gate) = gate {
                rejections.push((id.clone(), gate));
                *eligible = false;
            }
        }
    } else if entries
        .iter()
        .any(|(candidate, eligible)| *eligible && !s.outside_used.contains(&candidate.account.id))
    {
        // Last resort, for new sessions and for a session whose source cannot
        // serve (D30 amendment 1). It is before C7 preference/gate partitions:
        // a healthy unmarked account cannot be bypassed by a reset or plan
        // ranking. The stopped source stays, for its near-reset hold below.
        entries.retain(|(candidate, _)| {
            let allowed = source.as_deref() == Some(candidate.account.id.as_str())
                || !s.outside_used.contains(&candidate.account.id);
            if !allowed {
                rejections.push((candidate.account.id.clone(), "outside_use_destination"));
            }
            allowed
        });
    }
    if let Some(id) = pinned
        && entries
            .iter()
            .any(|(c, eligible)| c.account.id == id && *eligible)
    {
        return (
            SelectionChoice::Selected { account: id.into() },
            SelectionLabel::Forced,
        );
    }
    struct SelectionBinding {
        key: String,
        account: String,
        last_used: DateTime<Utc>,
    }
    let mut bound = key
        .filter(|_| !model_move)
        .and_then(|k| affinity::retained_binding(inputs, k))
        .map(|b| SelectionBinding {
            key: b.key.clone(),
            account: b.account.clone(),
            last_used: b.last_used,
        });
    if let (Some(anchor), Some(key)) = (&plan.anchor, key.filter(|_| !model_move)) {
        let b = bound.get_or_insert_with(|| SelectionBinding {
            key: key.to_owned(),
            account: anchor.clone(),
            last_used: now,
        });
        b.account = anchor.clone();
    }
    let bound_account = bound.as_ref().map(|b| b.account.clone());
    let mut reason = SelectionLabel::New;
    let mut boost_target = None;
    if let Some(b) = bound {
        reason = SelectionLabel::Forced;
        if let Some((c, eligible)) = entries.iter().find(|(c, _)| c.account.id == b.account) {
            if hold_allowed
                && c.account.user_state == UserState::Active
                && let Health::Cooling {
                    reason: HealthReason::Quota,
                    until,
                    scope,
                } = &c.account.health
                && let Some(quota) = &c.account.quota_cooling
                && *until > now
                && (scope == "account"
                    || scope
                        .strip_prefix("model:")
                        .is_some_and(|m| model == Some(m)))
            {
                let reset = quota.reset_at;
                if reset > now
                    && (reset - now).to_std().is_ok_and(|wait| {
                        wait <= Duration::from_secs(plan.settings.reset_wait_secs)
                    })
                {
                    return (SelectionChoice::Hold { until: reset }, reason);
                }
                let skip_reason = if reset <= now {
                    "reset_elapsed"
                } else if reset.signed_duration_since(now).to_std().is_err() {
                    "reset_before_now"
                } else {
                    "reset_beyond_hold_bound"
                };
                diagnostics.push(HoldDiagnostic {
                    account: b.account.clone(),
                    reason: skip_reason,
                });
            }
            // D41/A': a crossed reserve whose window resets within the bound
            // holds like a genuine limit on that window.
            if hold_allowed
                && !*eligible
                && effective_for(inputs, c, model).eligible_at(model, now)
                && let Some(reset) = c.account.reserve_hold_until(
                    c.quota.as_ref(),
                    now,
                    plan.settings.reset_wait_secs,
                )
            {
                return (SelectionChoice::Hold { until: reset }, reason);
            }
            if *eligible && plan.settings.mode != crate::routing::Mode::Rebalance {
                return (
                    SelectionChoice::Selected {
                        account: b.account.clone(),
                    },
                    if m::has_overload_mark(inputs, &b.key).expect("selection context") {
                        SelectionLabel::MarkWait
                    } else {
                        SelectionLabel::Forced
                    },
                );
            }
            if *eligible && s.affinity.active.contains(group(&b.key)) {
                return (
                    SelectionChoice::Selected {
                        account: b.account.clone(),
                    },
                    if m::has_overload_mark(inputs, &b.key).expect("selection context") {
                        SelectionLabel::MarkWait
                    } else {
                        SelectionLabel::Forced
                    },
                );
            }
            let marked = m::has_overload_mark(inputs, &b.key).expect("selection context");
            if marked && *eligible {
                let known_cost = !s.unknown_cost.contains(group(&b.key))
                    && s.last_request_bytes
                        .get(group(&b.key))
                        .is_some_and(|n| *n > 0 && *n <= s.metrics.config.churn.max_move_bytes);
                let room_elsewhere = known_cost
                    && entries.iter().any(|(candidate, eligible)| {
                        candidate.account.id != b.account
                            && *eligible
                            && s.metrics
                                .overload_marks
                                .get(group(&b.key))
                                .is_some_and(|mark| mark.from == b.account)
                            && m::rebalance_target_for(
                                inputs,
                                &b.account,
                                candidate,
                                Some(group(&b.key)),
                            )
                            .expect("selection context")
                            && s.policy
                                .discretionary_allowed(Some(&candidate.account.id), now)
                                .expect("validated target pool")
                    });
                // Any discretionary veto waits on the existing mark. In
                // particular, fresh/uncapped targets must not erase a mark
                // while group, revisit, pool or cost guards are active.
                let guard_waiting = !known_cost
                    || !s
                        .policy
                        .discretionary_allowed(None, now)
                        .expect("validated target pool")
                    || entries.iter().any(|(candidate, eligible)| {
                        *eligible
                            && candidate.account.id != b.account
                            && m::rebalance_target_waiting_for(
                                inputs,
                                &b.account,
                                candidate,
                                Some(group(&b.key)),
                            )
                            .expect("selection context")
                            && (m::placement_capped_for(inputs, candidate)
                                .expect("selection context")
                                || !s
                                    .policy
                                    .discretionary_allowed(Some(&candidate.account.id), now)
                                    .expect("validated target pool"))
                    });
                if !room_elsewhere
                    && guard_waiting
                    && m::active_sessions(inputs, &b.account).expect("selection context")
                        > m::spread_threshold(inputs, &b.account).expect("selection context")
                {
                    return (
                        SelectionChoice::Selected {
                            account: b.account.clone(),
                        },
                        SelectionLabel::MarkWait,
                    );
                }
                if !room_elsewhere
                    || m::active_sessions(inputs, &b.account).expect("selection context")
                        <= m::spread_threshold(inputs, &b.account).expect("selection context")
                {
                    // choose_with_hold clears this mark when it reserves
                    // the unchanged binding. Preview remains read-only.
                    return (
                        SelectionChoice::Selected {
                            account: b.account.clone(),
                        },
                        SelectionLabel::Forced,
                    );
                }
                // Use the ordinary C7 ordering below, restricted to real
                // eligible targets with room rather than candidate id order.
                reason = SelectionLabel::Overload;
            }
            if *eligible && !marked {
                let g = group(&b.key);
                let last = s
                    .affinity
                    .groups
                    .get(g)
                    .map_or(b.last_used, |entry| entry.last_used);
                let at_capacity = m::active_sessions(inputs, &b.account)
                    .expect("selection context")
                    >= m::spread_threshold(inputs, &b.account).expect("selection context");
                let cold = !protected(inputs, g)
                    && idle(now, last) >= s.metrics.config.rebalance_idle_secs;
                // 세션이 이동을 허용하고 요청이 끝난 시점에만 부스트를 검토한다.
                // 일반 재배치와 동일한 비용·권한·진동 방지 검사를 통과해야 한다.
                if !protected(inputs, g)
                    && parent.is_none()
                    && pinned.is_none()
                    && !model_move
                    && s.root_hint.is_none()
                    && preference.is_none_or(|p| p.account.is_none() && p.coverage.is_none())
                    // 공통 마감만 적용된 출발 계정은 더 이른 개별 이동 요청을 막지 않는다.
                    && s.metrics.boost_deadlines.get(&b.account).is_none_or(|at| {
                        let shared = match s.provider {
                            Provider::Codex => s.metrics.config.codex_reset_at,
                            Provider::Claude => s.metrics.config.claude_reset_at,
                        };
                        shared > 0 && DateTime::from_timestamp(shared, 0) == Some(*at)
                    })
                    && s.last_request_bytes
                        .get(g)
                        .is_some_and(|n| *n > 0 && *n <= 524_288)
                {
                    boost_target = entries
                        .iter()
                        .filter(|(target, ok)| {
                            *ok && target.account.id != b.account
                                && s.metrics.boost_moves.get(&target.account.id) == Some(&true)
                                && s.metrics
                                    .boost_deadlines
                                    .get(&target.account.id)
                                    .is_some_and(|until| *until > now)
                                && !s
                                    .metrics
                                    .pacing
                                    .get(&target.account.id)
                                    .copied()
                                    .unwrap_or(false)
                                && m::rebalance_target_for(inputs, &b.account, target, Some(g))
                                    .expect("selection context")
                                && s.policy
                                    .discretionary_allowed(Some(&target.account.id), now)
                                    .expect("validated target pool")
                        })
                        .min_by(|(x, _), (y, _)| {
                            s.metrics
                                .boost_deadlines
                                .get(&x.account.id)
                                .cmp(&s.metrics.boost_deadlines.get(&y.account.id))
                        })
                        .map(|(target, _)| target.account.id.as_str());
                }
                if (!cold && boost_target.is_none())
                    || !s
                        .policy
                        .discretionary_allowed(None, now)
                        .expect("validated target pool")
                    || s.unknown_cost.contains(group(&b.key))
                    || s.last_request_bytes.get(group(&b.key)).is_none_or(|bytes| {
                        *bytes == 0 || *bytes > s.metrics.config.churn.max_move_bytes
                    })
                    || (boost_target.is_none()
                        && !at_capacity
                        && !c.account.drain
                        && m::metrics_for(inputs, c, true)
                            .expect("selection context")
                            .gate)
                {
                    return (
                        SelectionChoice::Selected {
                            account: b.account.clone(),
                        },
                        reason,
                    );
                }
                reason = if marked {
                    SelectionLabel::Overload
                } else {
                    SelectionLabel::ColdRebalance
                };
            }
        }
    } else if let Some(p) = parent.and_then(|p| affinity::retained_binding(inputs, p)) {
        if entries
            .iter()
            .any(|(c, eligible)| c.account.id == p.account && *eligible)
        {
            return (
                SelectionChoice::Selected {
                    account: p.account.clone(),
                },
                SelectionLabel::Inherited,
            );
        }
    } else if key.is_none()
        && let Some(id) = inputs.sticky.get(provider.as_str())
        && entries
            .iter()
            .any(|(c, eligible)| &c.account.id == id && *eligible)
    {
        return (
            SelectionChoice::Selected {
                account: id.clone(),
            },
            reason,
        );
    }
    let eligible: Vec<_> = entries
        .into_iter()
        .filter(|(c, eligible)| {
            if c.account.drain {
                rejections.push((c.account.id.clone(), "drain"));
            }
            !c.account.drain && *eligible
        })
        .map(|(c, _)| {
            (
                c,
                m::metrics_for(inputs, c, false).expect("selection context"),
            )
        })
        .collect();
    let eligible: Vec<_> = eligible
        .into_iter()
        .filter(|(c, _)| {
            if !matches!(
                reason,
                SelectionLabel::Overload | SelectionLabel::ColdRebalance
            ) {
                return true;
            }
            // 임시로 넓힌 분산 기준으로 일반 유휴·과부하 재배치가 우회하면 안 된다.
            let boosted = s.metrics.boost_moves.contains_key(&c.account.id);
            let allowed = (!boosted || boost_target == Some(c.account.id.as_str()))
                && bound_account.as_ref().is_some_and(|source| {
                    source != &c.account.id
                        && m::rebalance_target_base_for(inputs, source, c, key.map(group))
                            .expect("selection context")
                })
                && key.is_some_and(|_| {
                    s.policy
                        .discretionary_allowed(Some(&c.account.id), now)
                        .expect("validated target pool")
                });
            if !allowed {
                rejections.push((c.account.id.clone(), "discretionary_target"));
            }
            allowed
        })
        .collect();
    let has_gate = eligible.iter().any(|(_, m)| m.gate);
    let pool: Vec<_> = eligible
        .iter()
        .filter(|(c, m)| {
            let allowed = !has_gate || m.gate;
            if !allowed {
                rejections.push((c.account.id.clone(), "placement_gate"));
            }
            allowed
        })
        .collect();
    let has_room = pool.iter().any(|(c, _)| {
        m::active_sessions(inputs, &c.account.id).expect("selection context")
            + m::reserved(inputs, &c.account.id, key.map(group)).expect("selection context")
            < m::spread_threshold(inputs, &c.account.id).expect("selection context")
    });
    let mut partition: Vec<_> = pool
        .into_iter()
        .filter(|(c, _)| {
            let allowed = !has_room
                || m::active_sessions(inputs, &c.account.id).expect("selection context")
                    + m::reserved(inputs, &c.account.id, key.map(group))
                        .expect("selection context")
                    < m::spread_threshold(inputs, &c.account.id).expect("selection context");
            if !allowed {
                rejections.push((c.account.id.clone(), "placement_room_partition"));
            }
            allowed
        })
        .collect();
    if reason == SelectionLabel::Overload {
        partition.retain(|(c, m)| {
            let allowed = m.gate
                && key
                    .and_then(|key| s.metrics.overload_marks.get(group(key)))
                    .is_some_and(|mark| {
                        mark.from != c.account.id
                            && m::rebalance_target_base_for(inputs, &mark.from, c, key.map(group))
                                .expect("selection context")
                            && key.is_some_and(|_| {
                                s.policy
                                    .discretionary_allowed(Some(&c.account.id), now)
                                    .expect("validated target pool")
                            })
                    });
            if !allowed {
                rejections.push((c.account.id.clone(), "overload_target_partition"));
            }
            allowed
        });
    }
    if reason == SelectionLabel::ColdRebalance {
        partition.retain(|(c, _)| {
            if boost_target.is_some_and(|id| c.account.id != id) {
                return false;
            }
            let allowed = bound_account.as_ref().is_some_and(|source| {
                source != &c.account.id
                    && m::rebalance_target_base_for(inputs, source, c, key.map(group))
                        .expect("selection context")
            }) && key.is_some_and(|_| {
                s.policy
                    .discretionary_allowed(Some(&c.account.id), now)
                    .expect("validated target pool")
            });
            if !allowed {
                rejections.push((c.account.id.clone(), "discretionary_target"));
            }
            allowed
        });
    }
    if matches!(
        reason,
        SelectionLabel::Overload | SelectionLabel::ColdRebalance
    ) {
        // A discretionary move cannot bypass a capped, non-pacing target
        // by reviving a pacing alternative. Resolve room, pacing, then cap.
        if partition.iter().any(|(c, _)| {
            !s.metrics
                .pacing
                .get(&c.account.id)
                .copied()
                .unwrap_or(false)
        }) {
            partition.retain(|(c, _)| {
                let allowed = !s
                    .metrics
                    .pacing
                    .get(&c.account.id)
                    .copied()
                    .unwrap_or(false);
                if !allowed {
                    rejections.push((c.account.id.clone(), "placement_pacing"));
                }
                allowed
            });
        }
        partition.retain(|(c, _)| {
            let allowed = !m::placement_capped_for(inputs, c).expect("selection context");
            if !allowed {
                rejections.push((c.account.id.clone(), "placement_cap"));
            }
            allowed
        });
    }
    if partition.is_empty()
        && matches!(
            reason,
            SelectionLabel::ColdRebalance | SelectionLabel::Overload
        )
        && let Some(account) = bound_account
    {
        return (
            SelectionChoice::Selected { account },
            if reason == SelectionLabel::Overload {
                SelectionLabel::MarkWait
            } else {
                SelectionLabel::Forced
            },
        );
    }
    let ratio = |c: &CandidateInput| {
        (m::active_sessions(inputs, &c.account.id).expect("selection context")
            + m::reserved(inputs, &c.account.id, key.map(group)).expect("selection context"))
            as f64
            / m::spread_threshold(inputs, &c.account.id).expect("selection context") as f64
    };
    let min_ratio = partition
        .iter()
        .map(|(c, _)| ratio(c))
        .min_by(f64::total_cmp);
    if !has_room && let Some(minimum) = min_ratio {
        partition.retain(|(c, _)| {
            let allowed = ratio(c) == minimum;
            if !allowed {
                rejections.push((c.account.id.clone(), "placement_load_partition"));
            }
            allowed
        });
    }
    // Step 4: form the gate-passing set before any pacing/cap ordering.
    // A lower-count or uncapped failing account must never displace it.
    let mut gated: Vec<_> = partition
        .iter()
        .filter(|entry| entry.1.gate)
        .map(|entry| (entry.0, &entry.1))
        .collect();
    let compare_room = if !gated.is_empty() {
        prefer_pacing_and_evidence(&mut gated, inputs, rejections);
        prefer(&mut gated, preference);
        prefer_root_hint(&mut gated, hinted_account);
        // Shadow policy only: keep all native partitions and preferences, and
        // refuse comparison unless the remaining destinations all have evidence.
        let use_shadow = shadow.is_some_and(|shadow| {
            let placement = matches!(
                reason,
                SelectionLabel::New | SelectionLabel::ColdRebalance | SelectionLabel::Overload
            );
            let comparable = placement
                && gated.len() > 1
                && gated
                    .iter()
                    .all(|(row, _)| shadow.runway.contains_key(&row.account.id));
            // If every destination fails, preserve the entire live ordering.
            let any_passes = gated
                .iter()
                .any(|(row, _)| shadow.runway.get(&row.account.id) == Some(&true));
            shadow.comparable.set(comparable);
            if comparable && any_passes {
                gated.retain(|(row, _)| shadow.runway.get(&row.account.id) == Some(&true));
                return true;
            }
            false
        });
        // Approximate reset cohorts require one fixed anchor.
        let anchor = gated
            .iter()
            .filter(|(_, m)| !m.unknown)
            .filter_map(|(_, m)| m.weekly)
            .min();
        gated.sort_by(|(a, x), (b, y)| {
            m::compare_gated(inputs, &a.account.id, x, &b.account.id, y, anchor)
                .expect("validated native account order")
        });
        !use_shadow
    } else {
        // 모든 계정이 배정 권장선을 넘었어도 새 대화에는 같은 절대량 기준을 쓴다.
        // 기존 대화의 이동과 측정치가 없는 경우는 기존 순서를 유지한다.
        gated = partition.iter().map(|entry| (entry.0, &entry.1)).collect();
        prefer_pacing_and_evidence(&mut gated, inputs, rejections);
        prefer(&mut gated, preference);
        prefer_root_hint(&mut gated, hinted_account);
        gated.sort_by(|(a, x), (b, y)| {
            x.usage
                .total_cmp(&y.usage)
                .then_with(|| account_cmp(inputs, &a.account.id, &b.account.id))
        });
        matches!(reason, SelectionLabel::New)
    };
    // 수동 배정, 대화 복귀, 강제 이동은 건드리지 않는다. 기존 보호와 분산 검사를 통과한
    // 후보 중 마감이 같은 경우에만 남은 절대량으로 순위를 다시 정한다.
    if matches!(reason, SelectionLabel::New)
        && bound_account.is_none()
        && parent.is_none()
        && pinned.is_none()
        && s.root_hint.is_none()
        && !model_move
        && preference.is_none_or(|p| p.account.is_none() && p.coverage.is_none())
    {
        if let Some(deadline) = gated
            .iter()
            .filter_map(|(row, _)| s.metrics.boost_deadlines.get(&row.account.id))
            .filter(|d| **d > now)
            .min()
        {
            gated.retain(|(row, _)| {
                s.metrics.boost_deadlines.get(&row.account.id) == Some(deadline)
            });
        } else if gated.len() > 1 && !s.metrics.boost_runout.is_empty() {
            // 마감 전 소진되고 오차 구간까지 확실히 앞서는 계정만 한 번 제외한다.
            let first = gated
                .iter()
                .find(|(row, _)| {
                    let Some((_, hi, true)) = s.metrics.boost_runout.get(&row.account.id) else {
                        return false;
                    };
                    gated.iter().all(|(other, _)| {
                        other.account.id == row.account.id
                            || s.metrics
                                .boost_runout
                                .get(&other.account.id)
                                .is_some_and(|(lo, _, _)| hi < lo)
                    })
                })
                .map(|(row, _)| row.account.id.clone());
            if let Some(id) = first {
                gated.retain(|(row, _)| row.account.id != id);
            }
        }
    }
    // Resolve the legacy order first. An unmeasured winner keeps exactly
    // that result; otherwise compare measured absolute room. Mixing a
    // token comparator with percent pairwise would be non-transitive.
    let legacy = gated.first().copied();
    let chosen =
        if compare_room && legacy.is_some_and(|(_, metric)| metric.remaining_tokens.is_some()) {
            gated
                .iter()
                .copied()
                .fold(legacy, |best, row| {
                    if row
                        .1
                        .remaining_tokens
                        .zip(best?.1.remaining_tokens)
                        .is_some_and(|(room, prior)| room > prior)
                    {
                        Some(row)
                    } else {
                        best
                    }
                })
                .map(|(candidate, _)| candidate)
        } else {
            legacy.map(|(candidate, _)| candidate)
        };
    (
        chosen.map_or(SelectionChoice::None, |c| SelectionChoice::Selected {
            account: c.account.id.clone(),
        }),
        reason,
    )
}

#[cfg(test)]
#[path = "selection/tests.rs"]
mod tests;
