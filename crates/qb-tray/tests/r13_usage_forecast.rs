//! Pure DTO/model/measurement regressions; no native window or account profile.
// DashboardState has private generation fields, so integration tests use public fields.
#![allow(clippy::field_reassign_with_default)]
#[path = "support/r13_usage_forecast_fixture.rs"]
mod fixture;

use chrono::Duration;
use qb_core::usage_forecast::{ForecastBasis, ForecastOutcome};
use qb_tray::{dashboard_model as m, state::DashboardState, v2};

fn row_mut(snapshot: &mut m::DashboardSnapshot) -> &mut v2::AccountRow {
    snapshot
        .accounts
        .sections
        .iter_mut()
        .flat_map(|s| &mut s.rows)
        .find(|a| a.raw.id == "steady")
        .unwrap()
}

#[test]
fn r13_forecast_shared_card_text_cold_steady_weekly_changing_and_credits() {
    let (clock, snapshot) = fixture::fixture();
    let view = m::project(&snapshot, &mut DashboardState::default(), &clock);
    for tile in &view.usage {
        let account = snapshot
            .accounts
            .sections
            .iter()
            .flat_map(|s| &s.rows)
            .find(|a| a.raw.id == tile.id)
            .unwrap();
        let forecast = account.raw.usage_forecast.as_ref().unwrap();
        let summary = qb_core::usage_forecast_display::summary(forecast, false);
        let expected = vec![summary.text];
        let detail = qb_core::usage_forecast_display::lines(
            forecast,
            account.raw.credits_in_use == Some(true),
        )
        .join("\n");
        assert_eq!(account.forecast_lines, expected);
        assert_eq!(account.forecast_tooltip, detail);
        assert_eq!(account.forecast_warning, summary.warning);
        assert_eq!(tile.forecast_tooltip, detail);
        assert_eq!(tile.forecast_warning, summary.warning);
        assert_eq!(tile.forecast_lines, expected);
        let group = view.groups.iter().find(|g| g.id == tile.id).unwrap();
        assert_eq!(group.forecast_lines, expected);
        assert_eq!(group.forecast_tooltip, detail);
        assert_eq!(group.forecast_warning, summary.warning);
    }
    let steady = view.usage.iter().find(|t| t.id == "steady").unwrap();
    let text = &steady.forecast_tooltip;
    for fragment in [
        "최근 속도",
        "12.0%/시간",
        "구간 평균",
        "1.0%/시간",
        "지금 속도면",
        "20.0%/시간",
        "변동 중",
        "크레딧",
        "가장 먼저 소진 예상",
    ] {
        assert!(text.contains(fragment), "missing {fragment}: {text}");
    }
    let cold = view.usage.iter().find(|t| t.id == "cold").unwrap();
    assert_eq!(cold.forecast_lines, ["측정 중"]);
    assert!(cold.projections.is_empty());
}

#[test]
fn r13_forecast_projection_uses_core_basis_and_clips_exhaustion_reset_and_edge() {
    let (clock, mut snapshot) = fixture::fixture();
    let mut state = DashboardState::default();
    let view = m::project(&snapshot, &mut state, &clock);
    let tile = view.usage.iter().find(|t| t.id == "steady").unwrap();
    let short = tile.projections.iter().find(|s| s.name == "5시간").unwrap();
    assert_eq!(
        short.points,
        [
            (clock.utc(), 30.),
            (clock.utc() + Duration::minutes(150), 0.)
        ]
    );
    let weekly = tile.projections.iter().find(|s| s.name == "주간").unwrap();
    assert_eq!(
        weekly.points,
        [(clock.utc(), 60.), (clock.utc() + Duration::hours(5), 55.)]
    );

    let window = &mut row_mut(&mut snapshot)
        .raw
        .usage_forecast
        .as_mut()
        .unwrap()
        .windows[0];
    window.basis = Some(ForecastBasis::Average);
    window.average_pct_per_hour = Some(4.);
    window.outcome = ForecastOutcome::NoExhaustionBeforeReset;
    window.exhaustion_at = None;
    window.reset_at = Some(clock.utc() + Duration::minutes(30));
    let view = m::project(&snapshot, &mut state, &clock);
    assert_eq!(
        view.usage
            .iter()
            .find(|t| t.id == "steady")
            .unwrap()
            .projections[0]
            .points,
        [
            (clock.utc(), 30.),
            (clock.utc() + Duration::minutes(30), 28.)
        ]
    );
}

#[test]
fn r13_forecast_future_lines_leave_observed_gaps_untouched() {
    let (clock, snapshot) = fixture::fixture();
    let mut state = DashboardState::default();
    let view = m::project(&snapshot, &mut state, &clock);
    let tile = view.usage.iter().find(|t| t.id == "steady").unwrap();
    assert!(tile.series[0].points.iter().any(|(_, p)| p.is_none()));
    assert!(
        tile.series
            .iter()
            .flat_map(|s| &s.points)
            .all(|(at, _)| *at <= clock.utc())
    );
    let mut later = clock.clone();
    later.now += Duration::milliseconds(500);
    let next = m::project(&snapshot, &mut state, &later);
    assert_eq!(view.usage[0].projections, next.usage[0].projections);
    assert_eq!(view.usage[0].forecast_lines, next.usage[0].forecast_lines);
}

#[test]
fn r13_forecast_cached_clock_advances_value_without_changing_selected_slope() {
    let (clock, snapshot) = fixture::fixture();
    let mut later = clock.clone();
    later.now += Duration::minutes(10);
    let view = m::project(&snapshot, &mut DashboardState::default(), &later);
    let tile = view.usage.iter().find(|t| t.id == "steady").unwrap();
    let short = tile.projections.iter().find(|s| s.name == "5시간").unwrap();
    assert_eq!(
        short.points,
        [
            (later.utc(), 28.),
            (clock.utc() + Duration::minutes(150), 0.)
        ]
    );
    for (name, rate) in [("5시간", 12.), ("주간", 1.)] {
        let points = tile
            .projections
            .iter()
            .find(|s| s.name == name)
            .unwrap()
            .points;
        let hours = (points[1].0 - points[0].0).num_microseconds().unwrap() as f64 / 3_600_000_000.;
        assert!(((points[0].1 - points[1].1) / hours - rate).abs() < 1e-9);
        assert!(points[0].0 >= m::usage_domain(&later).1 - Duration::hours(5));
    }
    let mut micro = snapshot.clone();
    let as_of = clock.utc() + Duration::microseconds(25);
    row_mut(&mut micro)
        .raw
        .usage_forecast
        .as_mut()
        .unwrap()
        .as_of = as_of;
    let mut micro_clock = clock.clone();
    micro_clock.now += Duration::microseconds(50);
    let view = m::project(&micro, &mut DashboardState::default(), &micro_clock);
    assert!(
        view.usage
            .iter()
            .find(|t| t.id == "steady")
            .unwrap()
            .projections
            .iter()
            .all(|s| s.points[0].0 == as_of && s.points[0].1.is_finite())
    );
}

#[test]
fn r13_forecast_absent_payload_is_measuring_and_unconfirmed_has_no_projection() {
    let (clock, mut snapshot) = fixture::fixture();
    row_mut(&mut snapshot).raw.health.kind = "needs_relogin".into();
    let view = m::project(&snapshot, &mut DashboardState::default(), &clock);
    assert!(
        view.usage
            .iter()
            .find(|t| t.id == "steady")
            .unwrap()
            .projections
            .is_empty()
    );
    let legacy = v2::project(
        r#"{"accounts":[{"id":"legacy","provider":"codex","user_state":"active"}]}"#,
        clock.utc().into(),
    )
    .unwrap();
    assert!(legacy.raw.accounts[0].usage_forecast.is_none());
    let mut state = DashboardState::default();
    let view = m::project(&m::DashboardSnapshot::new(legacy), &mut state, &clock);
    assert_eq!(view.usage[0].forecast_lines, ["측정 중"]);
    assert_eq!(view.usage[0].forecast_tooltip, "측정 중");
    assert!(!view.usage[0].forecast_warning);
    assert!(view.usage[0].projections.is_empty());
}
