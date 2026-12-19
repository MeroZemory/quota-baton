use super::*;
use crate::dashboard_fixtures as fixtures;
fn view(state: &mut DashboardState) -> m::DashboardView {
    m::project(&fixtures::snapshot(), state, &fixtures::clock())
}

#[test]
fn r18_subscription_facts_are_read_only_measured_card_lines_on_both_dashboard_tabs() {
    for language in [crate::i18n::UiLanguage::Ko, crate::i18n::UiLanguage::En] {
        crate::i18n::with_language(language, || {
            let clock = fixtures::clock();
            let wire = serde_json::json!({"accounts":[{
                "id":"cx-a","provider":"codex","label":"Synthetic date card","plan":"plus",
                "user_state":"active","health":{"kind":"ready"},"pool_eligible":true,
                "subscription":{"provider":"codex","active_start":null,
                    "active_until":"2026-10-20T23:30:00Z","last_checked":"2026-10-01T00:00:00Z"}
            }]});
            let mut data = fixtures::snapshot();
            data.accounts = v2::project(&wire.to_string(), clock.utc().into()).unwrap();
            data.sessions.sessions.retain(|s| s.account == "cx-a");
            for tab in [Tab::Overview, Tab::Usage] {
                let mut state = DashboardState {
                    tab,
                    grouped: true,
                    range: Range::All,
                    ..Default::default()
                };
                let mut v = m::project(&data, &mut state, &clock);
                // Keep the account card in the viewport rather than below provider charts.
                v.provider_usage.clear();
                let lines = &v.groups[0].subscription_lines;
                assert_eq!(lines.len(), 3);
                assert!(
                    lines[0].ends_with("10/21"),
                    "dashboard dates follow its clock offset"
                );
                assert_eq!(v.usage[0].subscription_lines, *lines);
                for size in [[1024., 640.], [1320., 960.]] {
                    let scene = Scene::build(&v, &state, size, &Metrics::default());
                    let nodes: Vec<_> = scene
                        .accessibility
                        .iter()
                        .filter(|n| n.key.contains(":subscription:"))
                        .collect();
                    assert_eq!(nodes.len(), lines.len());
                    for (line, node) in lines.iter().zip(&nodes) {
                        assert_eq!(&node.name, line);
                        assert_eq!(node.role, Role::Text);
                        assert!(node.target.is_none());
                        assert!(node.rect.left >= 0. && node.rect.right <= size[0]);
                        assert!(scene.draw.iter().any(|d| matches!(d,
                            Draw::Text { measure, rect, color: Color::Secondary, .. }
                            if &measure.text == line && *rect == node.rect)));
                    }
                    for pair in nodes.windows(2) {
                        assert!(pair[0].rect.bottom < pair[1].rect.top);
                    }
                }
            }
        });
    }
}

#[test]
fn r14_move_cost_is_accessible_on_overview_and_usage_at_minimum_size() {
    for tab in [Tab::Overview, Tab::Usage] {
        let mut state = DashboardState {
            tab,
            ..Default::default()
        };
        let mut v = view(&mut state);
        v.move_cost_lines = Some([
            "계정 이동으로 다시 읽은 토큰 · 1시간 최소 1234 토큰 · 24시간 미측정".into(),
            "측정 1회 · 미측정 2회 · 10/22 13:00부터 관측".into(),
        ]);
        let scene = Scene::build(&v, &state, [1024., 640.], &Metrics::default());
        for (i, text) in v.move_cost_lines.as_ref().unwrap().iter().enumerate() {
            let node = scene
                .accessibility
                .iter()
                .find(|n| n.key == format!("move-cost:{i}"))
                .unwrap();
            assert_eq!(&node.name, text);
            assert_eq!(node.role, Role::Text);
            assert!(node.rect.left >= 0. && node.rect.right <= 1024.);
            assert!(node.rect.top >= 0. && node.rect.bottom <= 640.);
            assert!(!node.hidden);
        }
    }
}

#[test]
fn r10_disconnected_manual_controls_are_dimmed_but_account_data_is_not() {
    let mut state = DashboardState::default();
    let mut v = view(&mut state);
    v.connection.core_ok = false;
    let scene = Scene::build(&v, &state, [1320., 960.], &Metrics::default());
    let mut alpha = 1.;
    let mut checked = std::collections::BTreeSet::new();
    for draw in &scene.draw {
        match draw {
            Draw::Alpha(next) => alpha = *next,
            Draw::Text { measure, .. }
                if ["개요", "계정별로 묶기", "폴더, 세션 번호, 계정 검색"]
                    .contains(&measure.text.as_str()) =>
            {
                assert_eq!(alpha, 0.5, "disabled control {}", measure.text);
                checked.insert(measure.text.as_str());
            }
            Draw::Text { measure, .. } if v.groups.iter().any(|g| g.name == measure.text) => {
                assert_eq!(alpha, 1.)
            }
            _ => {}
        }
    }
    assert_eq!(checked.len(), 3);
}

#[test]
fn r10_no_matching_search_is_centered_with_forty_dip_padding() {
    for size in [[1024., 640.], [1320., 960.]] {
        let mut state = DashboardState {
            search: "zzz-no-synthetic-match".into(),
            ..Default::default()
        };
        let v = view(&mut state);
        let scene = Scene::build(&v, &state, size, &Metrics::default());
        let viewport = scene
            .content
            .iter()
            .find(|r| r.region == ScrollRegion::Table)
            .unwrap()
            .viewport;
        let node = scene
            .accessibility
            .iter()
            .find(|n| n.key == "empty:search")
            .unwrap();
        assert_eq!(node.role, Role::Text);
        assert_eq!(node.parent.as_deref(), Some("sessions:table"));
        assert_eq!(
            node.name,
            format!("“{}”와 맞는 세션이 없습니다", state.search)
        );
        let text = node.rect;
        assert_eq!(text.top - viewport.top, 40.);
        assert_eq!(text.left - viewport.left, 40.);
        assert_eq!(viewport.right - text.right, 40.);
        assert!(text.top - viewport.top >= 40. && viewport.bottom - text.bottom >= 40.);
        assert!(
            scene
                .draw
                .iter()
                .any(|d| matches!(d, Draw::Text { rect, measure, .. }
            if *rect == text && measure.align == TextAlign::Center))
        );
    }
}

#[test]
fn r10_event_filters_use_twenty_eight_dip_pills_without_changing_other_controls() {
    let mut state = DashboardState {
        tab: Tab::Events,
        ..Default::default()
    };
    let v = view(&mut state);
    let scene = Scene::build(&v, &state, [1320., 960.], &Metrics::default());
    let filters: Vec<_> = scene
        .targets
        .iter()
        .filter(|t| matches!(t.target, Target::EventFilter(_)))
        .collect();
    assert_eq!(filters.len(), v.event_counts.len());
    for filter in filters {
        assert_eq!(height(filter.rect), 28.);
        assert!(
            scene
                .draw
                .iter()
                .any(|d| matches!(d, Draw::Stroke { rect, radius, .. }
            if *rect == filter.rect && *radius == 14.))
        );
    }
    let search = scene
        .targets
        .iter()
        .find(|t| t.target == Target::EventSearch)
        .unwrap();
    assert!(
        scene
            .draw
            .iter()
            .any(|d| matches!(d, Draw::Stroke { rect, radius, .. }
        if *rect == search.rect && *radius == 4.))
    );
}

#[test]
fn r13_header_load_is_plain_count_and_crowded_at_the_threshold() {
    for threshold in [5_u64, 21] {
        for active in [0, 1, threshold - 1, threshold, threshold + 1] {
            for offset in [0., 96.] {
                let mut state = DashboardState {
                    table_offset: offset,
                    ..Default::default()
                };
                let mut v = view(&mut state);
                v.groups.truncate(1);
                v.groups[0].threshold = Some(threshold);
                v.groups[0].active = active;
                let scene = Scene::build(&v, &state, [1320., 960.], &Metrics::default());
                let text = format!("활성 {active}");
                assert!(scene.draw.iter().any(|d| matches!(d,
                    Draw::Text { measure, .. } if measure.text == text)));
                assert!(!scene.draw.iter().any(|d| matches!(d,
                    Draw::Text { measure, .. } if measure.text.contains(&format!("{active} / {threshold}")))));
                assert_eq!(
                    scene.draw.iter().any(|d| matches!(d,
                    Draw::Text { measure, .. } if measure.text == "몰림")),
                    active >= threshold
                );
                let explanation = format!(
                    "분산 기준 {threshold}개에 도달해 새 세션은 다른 계정을 우선합니다. 제한이 아니며 세션은 계속 받습니다."
                );
                assert_eq!(
                    scene.tooltips.iter().any(|t| t.text == explanation),
                    active >= threshold
                );
                assert!(scene.accessibility.iter().any(|n| n.name.contains(&text)));
            }
        }
    }
}

#[test]
fn r13_extreme_header_count_is_measured_and_work_does_not_scale_with_threshold() {
    let threshold = i64::MAX as u64;
    for size in [[1024., 640.], [1180., 960.], [1320., 960.]] {
        for active in [0, threshold] {
            let mut state = DashboardState::default();
            let mut v = view(&mut state);
            v.groups.truncate(1);
            v.groups[0].threshold = Some(threshold);
            v.groups[0].active = active;
            let id = v.groups[0].id.clone();
            let count = format!("활성 {active}");
            let probe = Scene::build(&v, &state, size, &Metrics::default());
            let measure = probe
                .measurements
                .iter()
                .find(|m| m.text == count && m.width == 4096.)
                .unwrap();
            let measured_count = count.chars().count() as f32 * 7.2 + 17.;
            let mut metrics = Metrics::default();
            metrics.widths.insert(measure.key(), measured_count);
            let scene = Scene::build(&v, &state, size, &metrics);
            let header = scene
                .targets
                .iter()
                .find(|n| n.target == Target::Group(id.clone()))
                .unwrap()
                .rect;
            let count_rect = scene
                .draw
                .iter()
                .find_map(|d| match d {
                    Draw::Text { rect, measure, .. } if measure.text == count => Some(*rect),
                    _ => None,
                })
                .unwrap();
            assert!(width(count_rect) >= measured_count.ceil());
            assert!(count_rect.left >= header.left && count_rect.right <= header.right);
            assert!(scene.draw.len() < 2000, "scene work must not scale with T");
            assert!(
                !scene
                    .draw
                    .iter()
                    .any(|d| matches!(d, Draw::Text { measure, .. }
                if measure.text == "…" || measure.text.contains(&format!("/ {threshold}"))))
            );
            assert!(scene.accessibility.iter().any(|n| n.name.contains(&count)));
            if active >= threshold {
                assert!(
                    scene
                        .tooltips
                        .iter()
                        .any(|t| t.text.contains(&format!("분산 기준 {threshold}개")))
                );
            }
        }
    }
}

#[test]
fn r10_retained_banner_and_polling_footer_use_the_last_data_time() {
    for connected in [false, true] {
        let mut data = fixtures::snapshot();
        let mut clock = fixtures::clock();
        data.data_at = Some(clock.utc());
        data.connection.core_ok = connected;
        data.connection.stream_ok = false;
        clock.now += chrono::Duration::seconds(30);
        let mut state = DashboardState::default();
        let v = m::project(&data, &mut state, &clock);
        let scene = Scene::build(&v, &state, [1320., 960.], &Metrics::default());
        let text: Vec<_> = scene
            .draw
            .iter()
            .filter_map(|d| match d {
                Draw::Text { measure, .. } => Some(measure.text.as_str()),
                _ => None,
            })
            .collect();
        assert!(
            text.iter()
                .any(|t| t.starts_with("15:42:08 기준 · 다시 연결 중"))
        );
        if !connected {
            assert!(
                text.iter()
                    .any(|t| t.contains("아래는 15:42:08의 마지막 값입니다"))
            );
        }
    }
}

#[test]
fn r10_linked_relogin_headers_show_the_reason_instead_of_retained_meters() {
    let mut data = fixtures::snapshot();
    data.accounts = v2::project(
        &serde_json::json!({"accounts":[{
            "id":"cl-a","provider":"claude","email":"linked@example.invalid",
            "user_state":"active","source":{"kind":"cpa","mode":"linked"},
            "health":{"kind":"needs_relogin"},"windows":[{"name":"5h","used_pct":10}]
        }]})
        .to_string(),
        fixtures::clock().utc().into(),
    )
    .unwrap();
    for row in &mut data.sessions.sessions {
        row.account = "cl-a".into();
        row.provider = "claude".into();
    }
    for offset in [0., 96.] {
        let mut state = DashboardState {
            table_offset: offset,
            ..Default::default()
        };
        let mut v = m::project(&data, &mut state, &fixtures::clock());
        v.provider_usage.clear(); // Isolate the account section; provider chart tests remain separate.
        assert!(v.groups.is_empty());
        let row = &v.excluded_rows[0];
        assert!(
            !row.menu.show_relogin,
            "linked accounts have no own-login action"
        );
        assert_eq!(row.raw.windows[0].used_pct, Some(10.));
        assert!(row.windows.is_empty());
        assert_eq!(
            v.usage[0].windows[0].remaining_pct, 90,
            "historical usage is retained outside the compact card"
        );
        let scene = Scene::build(&v, &state, [1024., 640.], &Metrics::default());
        let text: Vec<_> = scene
            .draw
            .iter()
            .filter_map(|d| match d {
                Draw::Text { measure, .. } => Some(measure.text.as_str()),
                _ => None,
            })
            .collect();
        assert!(text.contains(&row.excluded_reason.unwrap()));
        assert!(!text.contains(&"90% 남음"));
        let node = scene
            .accessibility
            .iter()
            .find(|n| n.key == "excluded:cl-a")
            .unwrap();
        assert!(node.name.contains(row.excluded_reason.unwrap()));
        assert!(!node.name.contains("90% 남음"));
        assert!(
            scene.session_rows.is_empty(),
            "only the excluded account card loses its session children"
        );
        assert_eq!(v.flat.len(), data.sessions.sessions.len());
        assert!(
            scene
                .targets
                .iter()
                .any(|hit| matches!(&hit.target,Target::OpenTrayAccount(id) if id=="cl-a")),
            "the compact row retains its menu, not an own-login action"
        );
    }
}

#[test]
fn r10_flat_account_chip_fits_its_column_and_leaves_the_session_id_visible() {
    for size in [[1024., 640.], [1180., 960.], [1320., 960.]] {
        let mut state = DashboardState {
            grouped: false,
            ..Default::default()
        };
        let mut v = view(&mut state);
        v.flat.truncate(1);
        v.flat[0].account = "very-long-synthetic-account-name".into();
        v.flat[0].account_provider = "Claude".into();
        v.flat[0].account_chip = Some(v2::Chip {
            text: "한도 도달".into(),
            tone: v2::Tone::Limit,
        });
        let scene = Scene::build(&v, &state, size, &Metrics::default());
        let accessible = scene
            .accessibility
            .iter()
            .find(|node| node.target == Some(Target::Session(v.flat[0].id.clone())))
            .unwrap();
        assert!(accessible.name.contains("Claude · 한도 도달"));
        let row = scene.session_rows[0].rect;
        let labels: Vec<_> = scene
            .draw
            .iter()
            .filter_map(|draw| match draw {
                Draw::Text { rect, measure, .. }
                    if rect.top >= row.top && rect.bottom <= row.bottom =>
                {
                    Some((*rect, measure.text.as_str()))
                }
                _ => None,
            })
            .collect();
        let (name, _) = labels
            .iter()
            .find(|(_, text)| *text == v.flat[0].account)
            .unwrap();
        let (provider, _) = labels
            .iter()
            .find(|(_, text)| *text == " · Claude")
            .unwrap();
        let (status, _) = labels
            .iter()
            .find(|(_, text)| *text == "한도 도달")
            .unwrap();
        assert!(name.right <= provider.left);
        assert!(provider.right + 6. <= status.left + 0.01);
        assert_eq!(height(*status), 16.);
        let suffix = format!(" · {}", v.flat[0].short_id);
        let (id, _) = labels.iter().find(|(_, text)| *text == suffix).unwrap();
        assert!(status.right <= id.left && id.right <= row.right);
    }
}
#[test]
fn r7_popup_targets_are_measured_modal_and_keyboard_order_excludes_underlay() {
    let mut state = DashboardState::default();
    state.activate(&Target::RangeMenu);
    let v = view(&mut state);
    let scene = Scene::build(&v, &state, [1024., 640.], &Metrics::default());
    assert!(scene.modal);
    assert_eq!(scene.focus_order().len(), 4);
    assert!(
        scene
            .focus_order()
            .iter()
            .all(|target| matches!(target, Target::Range(_)))
    );
    assert_eq!(scene.hit_test(1., 1.), Some(&Target::DismissPopup));
    let target = scene
        .targets
        .iter()
        .find(|h| h.target == Target::Range(Range::All))
        .unwrap();
    assert!(target.enabled);
    state.activate(&target.target);
    assert_eq!(state.range, Range::All);
    assert_eq!(state.popup, None);
}
#[test]
fn r7_semantic_keys_are_unique_and_parent_chart_nodes_exist() {
    let mut state = DashboardState {
        tab: Tab::Events,
        event_filter: EventFilter::All,
        ..Default::default()
    };
    for tab in [Tab::Overview, Tab::Events, Tab::Usage] {
        state.tab = tab;
        let v = view(&mut state);
        let scene = Scene::build(&v, &state, [1320., 960.], &Metrics::default());
        let mut keys = std::collections::BTreeSet::new();
        for node in &scene.accessibility {
            assert!(
                keys.insert(node.key.clone()),
                "duplicate UIA key {}",
                node.key
            );
        }
        for node in &scene.accessibility {
            if let Some(parent) = &node.parent {
                assert!(keys.contains(parent));
            }
        }
    }
}
#[test]
fn r7_keyboard_reveal_uses_full_row_geometry_and_rebuilds_visible_semantics() {
    let mut state = DashboardState::default();
    let v = view(&mut state);
    let scene = Scene::build(&v, &state, [1024., 640.], &Metrics::default());
    let region = scene
        .content
        .iter()
        .find(|r| r.region == ScrollRegion::Table)
        .unwrap();
    let row = scene
        .session_rows
        .iter()
        .find(|r| r.rect.top >= region.viewport.bottom)
        .unwrap();
    let id = row.id.clone();
    let node = scene
        .accessibility
        .iter()
        .find(|n| n.key == format!("session:{id}"))
        .unwrap();
    assert_eq!(height(node.rect), 0.);
    let offset = scene.reveal_session(&id).unwrap();
    assert!(offset > 0. && offset <= region.max_offset);
    state.table_offset = offset;
    let scene = Scene::build(&v, &state, [1024., 640.], &Metrics::default());
    let node = scene
        .accessibility
        .iter()
        .find(|n| n.key == format!("session:{id}"))
        .unwrap();
    assert_eq!(height(node.rect), 35.);
    assert_eq!(scene.reveal_session(&id), Some(offset));
    assert_eq!(scene.reveal_session("missing"), None);
    assert!(
        scene
            .targets
            .iter()
            .any(|hit| hit.target == Target::Session(id.clone()) && hit.rect == node.rect)
    );
}
#[test]
fn r7_default_and_narrow_scenes_keep_all_hits_inside_client_and_same_semantic_rects() {
    for size in [[1320., 960.], [1024., 640.], [1179., 800.], [1180., 800.]] {
        for tab in [Tab::Overview, Tab::Events, Tab::Usage] {
            let mut state = DashboardState {
                tab,
                ..Default::default()
            };
            let v = view(&mut state);
            let scene = Scene::build(&v, &state, size, &Metrics::default());
            for hit in &scene.targets {
                assert!(hit.rect.left >= 0. && hit.rect.top >= 0.);
                assert!(hit.rect.right <= size[0] && hit.rect.bottom <= size[1]);
                assert!(width(hit.rect) > 0. && height(hit.rect) > 0.);
                let name = scene
                    .accessibility
                    .iter()
                    .find(|n| n.target.as_ref() == Some(&hit.target) && n.rect == hit.rect);
                assert!(
                    name.is_some(),
                    "missing semantic bounds for {:?}",
                    hit.target
                );
                assert_eq!(
                    scene.hit_test(
                        (hit.rect.left + hit.rect.right) / 2.,
                        (hit.rect.top + hit.rect.bottom) / 2.
                    ),
                    Some(&hit.target)
                );
            }
            let mut depth = 0;
            for draw in &scene.draw {
                match draw {
                    Draw::Clip(_) => depth += 1,
                    Draw::Unclip => {
                        assert!(depth > 0);
                        depth -= 1;
                    }
                    _ => {}
                }
            }
            assert_eq!(depth, 0);
        }
    }
}
#[test]
fn r10_narrow_recent_strip_preserves_list_height_and_wide_side_scroll() {
    for (size, stacked) in [([1320., 960.], false), ([1024., 640.], true)] {
        let mut state = DashboardState {
            table_offset: 1e6,
            side_offset: 1e6,
            ..Default::default()
        };
        let v = view(&mut state);
        let scene = Scene::build(&v, &state, size, &Metrics::default());
        let table = scene
            .content
            .iter()
            .find(|r| r.region == ScrollRegion::Table)
            .unwrap();
        if stacked {
            assert!(!scene.content.iter().any(|r| r.region == ScrollRegion::Side));
            let link = scene
                .targets
                .iter()
                .find(|h| h.target == Target::AllEvents)
                .unwrap();
            assert!(link.rect.top > table.viewport.bottom);
            let mut without_provider = v.clone();
            without_provider.provider_summaries.clear();
            let baseline = Scene::build(&without_provider, &state, size, &Metrics::default());
            let baseline_table = baseline
                .content
                .iter()
                .find(|r| r.region == ScrollRegion::Table)
                .unwrap();
            let added = scene
                .accessibility
                .iter()
                .filter(|node| node.key.starts_with("provider:") && node.key.ends_with(":forecast"))
                .map(|node| height(node.rect) + 6.)
                .sum::<f32>();
            assert_eq!(
                height(baseline_table.viewport) - height(table.viewport),
                added
            );
            assert!(height(baseline_table.viewport) / 35. >= 10.);
            assert!(height(table.viewport) / 35. >= 8.);
            assert_eq!(height(link.rect), 28.);
        } else {
            let side = scene
                .content
                .iter()
                .find(|r| r.region == ScrollRegion::Side)
                .unwrap();
            assert!(side.viewport.left > table.viewport.right);
        }
        for r in &scene.content {
            assert!(r.offset >= 0. && r.offset <= r.max_offset);
            assert!((r.max_offset - (r.content_height - height(r.viewport)).max(0.)).abs() < 0.1);
        }
    }
}
#[test]
fn r7_columns_drop_memo_then_start_then_model_never_scroll_horizontally() {
    let wide = columns(1100., true);
    assert!(wide.iter().any(|c| c.0 == SortKey::Memo));
    let medium = columns(900., true);
    assert!(!medium.iter().any(|c| c.0 == SortKey::Memo));
    assert!(medium.iter().any(|c| c.0 == SortKey::Start));
    let narrow = columns(800., true);
    assert!(!narrow.iter().any(|c| c.0 == SortKey::Start));
    assert!(narrow.iter().any(|c| c.0 == SortKey::Model));
    let tight = columns(640., true);
    assert!(!tight.iter().any(|c| c.0 == SortKey::Model));
    assert!(tight.iter().map(|c| c.2).sum::<f32>() <= 640.);
}
#[test]
fn r7_whole_row_hits_selection_group_disclosure_and_sort_semantics() {
    let mut state = DashboardState::default();
    let v = view(&mut state);
    let scene = Scene::build(&v, &state, [1320., 960.], &Metrics::default());
    let row = scene
        .targets
        .iter()
        .find(|h| matches!(h.target, Target::Session(_)))
        .unwrap();
    for x in [row.rect.left + 1., row.rect.right - 1.] {
        assert_eq!(
            scene.hit_test(x, row.rect.top + height(row.rect) / 2.),
            Some(&row.target)
        );
    }
    assert!(scene.accessibility.iter().any(|n| n.expanded == Some(true)));
    state.grouped = false;
    let v = view(&mut state);
    let scene = Scene::build(&v, &state, [1320., 960.], &Metrics::default());
    assert!(
        scene
            .accessibility
            .iter()
            .any(|n| n.role == Role::ColumnHeader)
    );
}
#[test]
fn r7_event_toolbar_measures_full_counts_and_wraps_without_overlapping_controls() {
    let mut state = DashboardState {
        tab: Tab::Events,
        ..Default::default()
    };
    let mut v = view(&mut state);
    for (_, count) in &mut v.event_counts {
        *count = 2000;
    }
    let probe = Scene::build(&v, &state, [1320., 960.], &Metrics::default());
    let mut metrics = Metrics::default();
    for measure in probe
        .measurements
        .iter()
        .filter(|measure| measure.width == 4096.)
    {
        metrics.widths.insert(
            measure.key(),
            if measure.text.starts_with("한도·계정 전환") || measure.text.starts_with("속도 조절")
            {
                110.
            } else {
                90.
            },
        );
    }
    for (size, toolbar_height) in [
        ([1320., 960.], 52.),
        ([1304., 889.], 52.),
        ([1024., 640.], 88.),
    ] {
        let scene = Scene::build(&v, &state, size, &metrics);
        let controls: Vec<_> = scene
            .targets
            .iter()
            .filter(|hit| {
                matches!(
                    hit.target,
                    Target::EventFilter(_) | Target::EventDaysMenu | Target::EventSearch
                )
            })
            .collect();
        assert_eq!(controls.len(), 9);
        for (i, control) in controls.iter().enumerate() {
            assert!(control.rect.left >= 20. && control.rect.right <= size[0] - 20.);
            for other in controls.iter().skip(i + 1) {
                assert!(intersection(control.rect, other.rect).is_none());
            }
            if let Target::EventFilter(filter) = control.target {
                let expected = if matches!(filter, EventFilter::Moves | EventFilter::Pacing) {
                    110.
                } else {
                    90.
                };
                assert!(width(control.rect) - 16. >= expected);
            }
        }
        let region = scene
            .content
            .iter()
            .find(|r| r.region == ScrollRegion::Events)
            .unwrap();
        let provider_height = scene
            .accessibility
            .iter()
            .filter(|node| node.key.starts_with("provider:") && node.key.ends_with(":forecast"))
            .map(|node| height(node.rect) + 6.)
            .sum::<f32>()
            + 6.;
        assert_eq!(region.viewport.top, 64. + provider_height + toolbar_height);
    }
}
#[test]
fn r7_future_reset_now_and_high_remaining_annotations_do_not_overlap() {
    let mut state = DashboardState {
        tab: Tab::Usage,
        ..Default::default()
    };
    let mut v = view(&mut state);
    // This regression exercises the account tile's annotation lanes. Provider
    // panels have their own plot/label containment regressions.
    v.provider_usage.clear();
    let mut tile = v.usage.remove(0);
    let now = v.clock.utc();
    tile.series = [("5시간", 88.), ("주간", 69.)]
        .into_iter()
        .map(|(name, value)| m::Series {
            name: name.into(),
            points: vec![(now - chrono::Duration::minutes(5), Some(value))],
            resets: vec![],
            future_resets: vec![now + chrono::Duration::minutes(90)],
            remaining: Some(value as u8),
        })
        .collect();
    v.usage = vec![tile];
    for size in [[1320., 960.], [1024., 640.]] {
        let scene = Scene::build(&v, &state, size, &Metrics::default());
        let plot = scene.charts[0].rect;
        let labels: Vec<_> = scene
            .draw
            .iter()
            .filter_map(|draw| {
                if let Draw::Text { rect, measure, .. } = draw {
                    Some((*rect, measure.text.as_str()))
                } else {
                    None
                }
            })
            .collect();
        let now_rect = labels.iter().find(|(_, text)| *text == "지금").unwrap().0;
        let reset_rect = labels
            .iter()
            .find(|(_, text)| text.ends_with(" 초기화"))
            .unwrap()
            .0;
        assert!(reset_rect.bottom <= now_rect.top);
        assert!(now_rect.bottom <= plot.top);
        let end: Vec<_> = labels
            .iter()
            .filter(|(_, text)| matches!(*text, "88%" | "69%"))
            .map(|(r, _)| *r)
            .collect();
        assert_eq!(end.len(), 2);
        assert!(intersection(end[0], end[1]).is_none());
        for r in end {
            assert!(r.top >= plot.top && r.bottom <= plot.bottom);
            assert!(intersection(r, reset_rect).is_none());
            assert!(intersection(r, now_rect).is_none());
        }
    }
}
#[test]
fn r7_usage_maximum_accounts_windows_and_points_stay_within_global_node_budget() {
    let mut state = DashboardState {
        tab: Tab::Usage,
        ..Default::default()
    };
    let mut v = view(&mut state);
    let template = v.usage[0].clone();
    let start = v.clock.day_start;
    v.usage = (0..128)
        .map(|account| {
            let mut tile = template.clone();
            tile.id = format!("synthetic-{account}");
            tile.subscription_lines = vec!["Synthetic observed provider date".into(); 3];
            tile.series = (0..16)
                .map(|window| {
                    let index = account * 16 + window;
                    let count = 24 + usize::from(index < 848);
                    m::Series {
                        name: format!("window-{window}"),
                        points: (0..count)
                            .map(|point| {
                                (
                                    start
                                        + chrono::Duration::milliseconds(
                                            (index * 25 + point) as i64,
                                        ),
                                    if point == 7 { None } else { Some(50.) },
                                )
                            })
                            .collect(),
                        resets: vec![
                            start + chrono::Duration::milliseconds((index * 25 + 11) as i64),
                        ],
                        future_resets: vec![],
                        remaining: Some(50),
                    }
                })
                .collect();
            tile
        })
        .collect();
    for size in [[1320., 960.], [1024., 640.]] {
        let scene = Scene::build(&v, &state, size, &Metrics::default());
        assert!(scene.accessibility.len() <= history::SCENE_NODE_BUDGET);
        assert!(scene.accessibility.len() < 16_384);
        assert_eq!(scene.charts.len(), 130);
        assert_eq!(
            scene
                .charts
                .iter()
                .filter(|c| c.provider_summary.is_none())
                .count(),
            128
        );
        assert_eq!(
            scene
                .charts
                .iter()
                .flat_map(|chart| &chart.series)
                .map(|s| s.points.len())
                .sum::<usize>(),
            50_000
        );
        let tables: Vec<_> = scene
            .accessibility
            .iter()
            .filter(|node| node.role == Role::Table && !node.key.starts_with("provider-usage:"))
            .collect();
        assert_eq!(tables.len(), 128);
        let rows = scene
            .accessibility
            .iter()
            .filter(|node| node.role == Role::Row)
            .count();
        assert!(rows <= history::SCENE_ROW_BUDGET);
        for table in tables {
            assert_eq!(table.value.as_deref(), Some("incomplete"));
            assert!(table.name.contains("대표"));
            assert_eq!(
                scene
                    .accessibility
                    .iter()
                    .filter(|node| node.parent.as_deref() == Some(&table.key)
                        && node.role == Role::ColumnHeader)
                    .count(),
                17
            );
            assert!(
                scene
                    .accessibility
                    .iter()
                    .filter(
                        |node| node.parent.as_deref() == Some(&table.key) && node.role == Role::Row
                    )
                    .count()
                    <= history::CHART_ROW_BUDGET
            );
        }
        assert!(scene.draw.iter().any(
            |draw| matches!(draw,Draw::Text{measure,..}if measure.text.contains("접근성 표: 대표"))
        ));
    }
}
#[test]
fn r7_usage_charts_have_table_children_whole_plot_hit_and_remaining_values() {
    let mut state = DashboardState {
        tab: Tab::Usage,
        ..Default::default()
    };
    let v = view(&mut state);
    let initial = Scene::build(&v, &state, [1320., 640.], &Metrics::default());
    let chart = initial.charts.iter().find(|c| c.id == "cx-a").unwrap();
    let region = initial
        .content
        .iter()
        .find(|r| r.region == ScrollRegion::Usage)
        .unwrap();
    let point = (chart.rect.left + 1., chart.rect.top + 1.);
    // Use the supported short viewport to place this retained chart below the clip.
    // Claude reset rows are absent; offscreen protection must not depend on their old height.
    assert!(point.1 >= region.viewport.bottom);
    assert_eq!(initial.hit_test(point.0, point.1), None);
    state.usage_offset =
        (region.offset + chart.rect.top - region.viewport.top - 8.).clamp(0., region.max_offset);
    let scene = Scene::build(&v, &state, [1320., 640.], &Metrics::default());
    let chart = scene.charts.iter().find(|c| c.id == "cx-a").unwrap();
    let viewport = scene
        .content
        .iter()
        .find(|r| r.region == ScrollRegion::Usage)
        .unwrap()
        .viewport;
    assert!(contains(
        viewport,
        chart.rect.left + 1.,
        chart.rect.top + 1.
    ));
    assert_eq!(
        scene.hit_test(chart.rect.left + 1., chart.rect.top + 1.),
        Some(&Target::Chart("cx-a".into()))
    );
    let chartkey = "chart:cx-a";
    let table = scene
        .accessibility
        .iter()
        .find(|n| n.parent.as_deref() == Some(chartkey) && n.role == Role::Table)
        .unwrap();
    assert!(table.hidden);
    assert!(
        scene
            .accessibility
            .iter()
            .any(|n| n.parent.as_deref() == Some(&table.key) && n.name.contains("90%"))
    );
    let tip = scene
        .chart_tooltip("cx-a", chart.rect.left + width(chart.rect) * 0.5)
        .unwrap();
    assert!(tip.text.contains("남음"));
    assert!(!tip.text.contains("사용"));
    assert!(scene.draw.iter().any(|d| matches!(
        d,
        Draw::Line {
            dash: Some([5., 3.]),
            ..
        }
    )));
}
#[test]
fn r7_measured_long_events_expand_content_and_all_text_uses_clip() {
    let mut data = fixtures::snapshot();
    data.activity[0].data.labels = vec!["긴이름".repeat(64)];
    data.activity[0].kind = "move".into();
    data.activity[0].data.reason = Some("overload".into());
    let mut state = DashboardState {
        tab: Tab::Events,
        event_filter: EventFilter::All,
        ..Default::default()
    };
    let v = m::project(&data, &mut state, &fixtures::clock());
    let first = Scene::build(&v, &state, [1024., 640.], &Metrics::default());
    let mut metrics = Metrics::default();
    for measure in &first.measurements {
        if measure.wrap {
            metrics.heights.insert(measure.key(), 400.);
        }
    }
    let measured = Scene::build(&v, &state, [1024., 640.], &metrics);
    let before = first
        .content
        .iter()
        .find(|r| r.region == ScrollRegion::Events)
        .unwrap();
    let after = measured
        .content
        .iter()
        .find(|r| r.region == ScrollRegion::Events)
        .unwrap();
    assert!(after.content_height > before.content_height);
    assert!(after.max_offset > 0.);
}

#[test]
fn r10_folded_event_body_uses_its_draw_width_and_full_measured_height() {
    for size in [[1024., 640.], [1179., 960.], [1180., 960.], [1320., 960.]] {
        for long_refs in [false, true] {
            for relogin in [false, true] {
                let mut state = DashboardState {
                    tab: Tab::Events,
                    event_filter: EventFilter::All,
                    ..Default::default()
                };
                let mut v = view(&mut state);
                v.events.truncate(1);
                let event = &mut v.events[0];
                event.body = "한도에 도달했습니다.\n같은 알림 2번 더 · 04:52, 04:44".into();
                event.account = Some("cl-a".into());
                event.account_label = Some(if long_refs {
                    "긴 계정 이름".repeat(32)
                } else {
                    "hello".into()
                });
                event.session = long_refs.then(|| "synthetic-session".into());
                event.session_label = long_refs.then(|| "긴 세션 이름".repeat(32));
                event.relogin = relogin;
                let body = event.body.clone();
                let key = format!("event:{}", event.seq);
                let probe = Scene::build(&v, &state, size, &Metrics::default());
                let (body_rect, body_measure) = probe
                    .draw
                    .iter()
                    .find_map(|draw| match draw {
                        Draw::Text { rect, measure, .. } if measure.text == body => {
                            Some((*rect, measure))
                        }
                        _ => None,
                    })
                    .unwrap();
                let viewport = probe
                    .content
                    .iter()
                    .find(|r| r.region == ScrollRegion::Events)
                    .unwrap()
                    .viewport;
                // A row is 2 DIP narrower than its card. Assert against the
                // actual drawn box, not another copy of the layout formula.
                let body_probes: Vec<_> = probe
                    .measurements
                    .iter()
                    .filter(|m| m.text == body && m.wrap)
                    .collect();
                assert!(body_probes.len() >= 2);
                assert!(body_probes.iter().all(|m| m.width == width(body_rect)));
                assert!(body_rect.left >= viewport.left && body_rect.right <= viewport.right);
                assert!(body_measure.wrap && body_measure.line_height == 16.);
                for measured_height in [32., 48., 128.] {
                    let mut metrics = Metrics::default();
                    metrics.heights.insert(body_measure.key(), measured_height);
                    let scene = Scene::build(&v, &state, size, &metrics);
                    let row = scene.accessibility.iter().find(|n| n.key == key).unwrap();
                    let (allocated, measure) = scene
                        .draw
                        .iter()
                        .find_map(|draw| match draw {
                            Draw::Text { rect, measure, .. } if measure.text == body => {
                                Some((*rect, measure))
                            }
                            _ => None,
                        })
                        .unwrap();
                    assert_eq!(measure.key(), body_measure.key());
                    assert_eq!(
                        height(allocated),
                        measured_height,
                        "all measured lines, including the repeat summary, need space"
                    );
                    assert_eq!(
                        height(row.rect),
                        measured_height + 50. + if relogin { 36. } else { 0. }
                    );
                    assert!(
                        allocated.bottom <= row.rect.bottom && allocated.bottom <= viewport.bottom
                    );
                    assert!(
                        row.name.ends_with(&body),
                        "full folded body stays in the semantic event"
                    );
                    assert!(measure.text.contains("\n같은 알림 2번 더 · 04:52, 04:44"));
                    if relogin {
                        let action = scene
                            .targets
                            .iter()
                            .find(|h| h.target == Target::OpenTrayAccount("cl-a".into()))
                            .unwrap();
                        assert!(
                            action.rect.top >= allocated.bottom
                                && action.rect.bottom <= row.rect.bottom
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn r10_empty_guidance_wraps_four_inline_mono_chips_with_the_complete_sentences() {
    let expected = "codex-qb나 claude-qb로 실행한 Codex·Claude가 요청을 보내면 여기에 바로 나타납니다. 그냥 codex나 claude로 실행하면 quota-baton을 거치지 않습니다.";
    let commands = [
        ("codex-qb", 130.25_f32),
        ("claude-qb", 141.5),
        ("codex", 90.75),
        ("claude", 103.125),
    ];
    let expected_runs = [
        "codex-qb",
        "나",
        "claude-qb",
        "로",
        "실행한",
        "Codex·Claude가",
        "요청을",
        "보내면",
        "여기에",
        "바로",
        "나타납니다.",
        "그냥",
        "codex",
        "나",
        "claude",
        "로",
        "실행하면",
        "quota-baton을",
        "거치지",
        "않습니다.",
    ];
    let mut data = fixtures::snapshot();
    data.sessions.sessions.clear();
    let mut state = DashboardState::default();
    let v = m::project(&data, &mut state, &fixtures::clock());
    for size in [[1024., 640.], [1320., 960.]] {
        let probe = Scene::build(&v, &state, size, &Metrics::default());
        let mut metrics = Metrics::default();
        // Deliberately distinct face metrics: a Text-face probe cannot satisfy
        // these Mono widths. This is injected geometry data, not a font test.
        for (command, natural) in commands {
            let probes: Vec<_> = probe
                .measurements
                .iter()
                .filter(|m| m.text == command && m.face == Face::Mono && m.width == 4096.)
                .collect();
            assert_eq!(probes.len(), 1, "each command needs a Mono width probe");
            metrics.widths.insert(probes[0].key(), natural);
            let mut wrong_face = (*probes[0]).clone();
            wrong_face.face = Face::Text;
            metrics.widths.insert(wrong_face.key(), 300.);
        }
        let scene = Scene::build(&v, &state, size, &metrics);
        let help = scene
            .accessibility
            .iter()
            .find(|n| n.key == "empty:sessions:help")
            .unwrap();
        assert_eq!(help.name, expected);
        assert_eq!(help.role, Role::Text);
        assert_eq!(help.parent.as_deref(), Some("empty:sessions"));
        assert!(help.target.is_none());
        assert_eq!(
            scene
                .accessibility
                .iter()
                .filter(|n| n.name == expected)
                .count(),
            1
        );
        assert!(
            height(help.rect) >= 40.,
            "narrow guidance must exercise wrapping"
        );
        let inside = |r: Rect| {
            r.left >= help.rect.left - 0.01
                && r.right <= help.rect.right + 0.01
                && r.top >= help.rect.top - 0.01
                && r.bottom <= help.rect.bottom + 0.01
        };
        let runs: Vec<_> = scene
            .draw
            .iter()
            .filter_map(|draw| match draw {
                Draw::Text { rect, measure, .. } if inside(*rect) => Some((*rect, measure)),
                _ => None,
            })
            .collect();
        assert_eq!(
            runs.iter()
                .map(|(_, m)| m.text.as_str())
                .collect::<Vec<_>>(),
            expected_runs
        );
        let chips: Vec<_> = runs
            .iter()
            .enumerate()
            .filter(|(_, (_, m))| m.face == Face::Mono)
            .collect();
        assert_eq!(chips.len(), 4);
        for ((index, (text_rect, measure)), (command, natural)) in chips.into_iter().zip(commands) {
            assert_eq!(measure.text, command);
            assert_eq!(measure.size, 12.);
            let chip = scene
                .draw
                .iter()
                .find_map(|draw| match draw {
                    Draw::Stroke {
                        rect,
                        color: Color::Border,
                        radius,
                        ..
                    } if *radius == 4.
                        && rect.left + 7. == text_rect.left
                        && rect.top + 2. == text_rect.top =>
                    {
                        Some(*rect)
                    }
                    _ => None,
                })
                .unwrap();
            assert!(inside(chip));
            assert_eq!(height(chip), 20.);
            assert_eq!(width(chip), natural.ceil() + 14.);
            assert!(scene.draw.iter().any(|draw| matches!(draw,Draw::Fill {rect,color:Color::Footer,radius} if *rect == chip && *radius == 4.)));
            let (suffix, suffix_measure) = runs[index + 1];
            assert!(matches!(suffix_measure.text.as_str(), "나" | "로"));
            assert_eq!(
                suffix.top, chip.top,
                "command and Korean suffix stay on one line"
            );
            assert_eq!(
                suffix.left, chip.right,
                "command chip stays inside its sentence"
            );
            assert!(
                !scene
                    .targets
                    .iter()
                    .any(|h| intersection(h.rect, chip).is_some()),
                "command examples are not actions"
            );
        }
        let mut lines = std::collections::BTreeMap::<i32, (f32, f32)>::new();
        for (r, m) in &runs {
            let top = r.top - if m.face == Face::Mono { 2. } else { 0. };
            let line = ((top - help.rect.top) / 20.).round() as i32;
            let left = r.left - if m.face == Face::Mono { 7. } else { 0. };
            let right = r.right + if m.face == Face::Mono { 7. } else { 0. };
            let bounds = lines.entry(line).or_insert((left, right));
            bounds.0 = bounds.0.min(left);
            bounds.1 = bounds.1.max(right);
        }
        assert!(lines.len() >= 2);
        assert_eq!(height(help.rect), lines.len() as f32 * 20.);
        for (line, (left, right)) in lines {
            assert!(line >= 0);
            assert!(
                ((left + right) - (help.rect.left + help.rect.right)).abs() < 0.1,
                "each wrapped sentence line stays centered"
            );
        }
        let recovery = scene
            .targets
            .iter()
            .find(|h| h.target == Target::Today)
            .unwrap();
        assert_eq!(recovery.rect.top - help.rect.bottom, 16.);
        assert_eq!(height(recovery.rect), 32.);
    }
}

#[test]
fn r7_no_sessions_block_is_centered_with_measured_text_and_no_column_header() {
    let mut data = fixtures::snapshot();
    data.sessions.sessions.clear();
    data.accounts = v2::project(
        &serde_json::json!({"accounts":[{
            "id":"cx-a","provider":"codex","plan":"plus","user_state":"active",
            "health":{"kind":"ready"},"source":{"kind":"oauth"}
        }]})
        .to_string(),
        fixtures::clock().utc().into(),
    )
    .unwrap();
    let mut state = DashboardState::default();
    let v = m::project(&data, &mut state, &fixtures::clock());
    assert!(v.excluded_rows.is_empty());
    for size in [[1320., 960.], [1024., 640.]] {
        let scene = Scene::build(&v, &state, size, &Metrics::default());
        let viewport = scene
            .content
            .iter()
            .find(|r| r.region == ScrollRegion::Table)
            .unwrap()
            .viewport;
        let cx = (viewport.left + viewport.right) / 2.;
        let button = scene
            .targets
            .iter()
            .find(|h| h.target == Target::Today)
            .unwrap();
        assert!(((button.rect.left + button.rect.right) / 2. - cx).abs() < 0.1);
        assert!(button.rect.top >= viewport.top && button.rect.bottom <= viewport.bottom);
        let icon = scene
            .draw
            .iter()
            .find_map(|d| match d {
                Draw::Fill { rect, radius, .. } if *radius == 24. && width(*rect) == 48. => {
                    Some(*rect)
                }
                _ => None,
            })
            .unwrap();
        assert!(
            ((icon.top + button.rect.bottom) / 2. - (viewport.top + viewport.bottom) / 2.).abs()
                < 0.1
        );
        let help = scene
            .accessibility
            .iter()
            .find(|n| n.key == "empty:sessions:help")
            .unwrap();
        assert!(width(help.rect) <= 620.);
        assert!(((help.rect.left + help.rect.right) / 2. - cx).abs() < 0.1);
        assert!(
            !scene
                .draw
                .iter()
                .any(|d| matches!(d,Draw::Text{measure,..}if measure.text=="모델"))
        );
        let centered = scene
            .draw
            .iter()
            .filter_map(|d| match d {
                Draw::Text { measure, .. } if matches!(measure.align, TextAlign::Center) => {
                    Some(measure)
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert!(centered.iter().any(|m| m.text.starts_with("최근 1시간")));
        assert!(help.name.starts_with("codex-qb나"));
        let mut leading = (*centered[0]).clone();
        leading.align = TextAlign::Leading;
        assert_ne!(leading.key(), centered[0].key());
    }
}
#[test]
fn r7_empty_accounts_search_and_disconnected_stale_are_semantic() {
    let mut state = DashboardState::default();
    let accounts = crate::v2::project("{\"accounts\":[]}", fixtures::clock().utc().into()).unwrap();
    let data = m::DashboardSnapshot::new(accounts);
    let v = m::project(&data, &mut state, &fixtures::clock());
    let scene = Scene::build(&v, &state, [1024., 640.], &Metrics::default());
    for (key, text) in [
        ("empty:accounts:title", "아직 계정이 없습니다"),
        ("empty:accounts:help", "Claude나 Codex 계정을 추가하세요."),
    ] {
        let node = scene
            .accessibility
            .iter()
            .find(|node| node.key == key)
            .unwrap();
        assert_eq!(node.role, Role::Text);
        assert!(node.name.starts_with(text));
        assert!(scene.draw.iter().any(|draw|matches!(draw,Draw::Text{rect,measure,..}if *rect==node.rect && measure.text==node.name)));
    }
    assert!(
        scene
            .targets
            .iter()
            .any(|h| h.target == Target::OpenTrayAdd)
    );
    let mut data = fixtures::snapshot();
    data.connection.core_ok = false;
    data.connection.stream_ok = false;
    let mut state = DashboardState {
        search: "no match".into(),
        ..Default::default()
    };
    let v = m::project(&data, &mut state, &fixtures::clock());
    let scene = Scene::build(&v, &state, [1024., 640.], &Metrics::default());
    assert!(
        scene
            .draw
            .iter()
            .any(|d| matches!(d,Draw::Alpha(n) if *n==0.5))
    );
    assert!(scene.draw.iter().any(
        |d| matches!(d,Draw::Text{measure,..} if measure.text.contains("맞는 세션이 없습니다"))
    ));
}
#[test]
fn r7_detail_prefix_stays_only_in_selected_panel_and_close_is_targeted() {
    let data = fixtures::snapshot();
    let mut state = DashboardState::default();
    let ticket = state
        .select(Some(data.sessions.sessions[0].id.clone()))
        .unwrap();
    state.publish_detail(
        &ticket,
        m::SessionDetail {
            session: data.sessions.sessions[0].clone(),
            original_short_id: Some("abcdefgh-private-rest".into()),
            ..Default::default()
        },
    );
    let v = m::project(&data, &mut state, &fixtures::clock());
    let scene = Scene::build(&v, &state, [1320., 960.], &Metrics::default());
    assert!(
        scene
            .targets
            .iter()
            .any(|h| h.target == Target::CloseDetail)
    );
    let text = scene
        .draw
        .iter()
        .filter_map(|d| {
            if let Draw::Text { measure, .. } = d {
                Some(measure.text.as_str())
            } else {
                None
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("abcdefgh"));
    assert!(!text.contains("private-rest"));
}

#[test]
fn r10_account_boxes_gap_group_children_and_header_height_are_shared_geometry() {
    let mut state = DashboardState::default();
    let v = view(&mut state);
    let scene = Scene::build(&v, &state, [1320., 960.], &Metrics::default());
    for group in &v.groups {
        let key = format!("group:{}", group.id);
        let node = scene.accessibility.iter().find(|n| n.key == key).unwrap();
        assert_eq!(node.role, Role::Group);
        assert!(node.name.contains(&group.name));
        for row in &group.rows {
            let child = scene
                .accessibility
                .iter()
                .find(|n| n.key == format!("session:{}", row.id))
                .unwrap();
            assert_eq!(child.parent.as_deref(), Some(key.as_str()));
        }
    }
    let boxes: Vec<_> = scene
        .draw
        .iter()
        .filter_map(|draw| match draw {
            Draw::Stroke {
                rect,
                color: Color::GroupBorder,
                radius,
                ..
            } if *radius == 6. => Some(*rect),
            _ => None,
        })
        .collect();
    assert_eq!(boxes.len(), v.groups.len());
    for (index, pair) in boxes.windows(2).enumerate() {
        let gap = if v.groups[index].provider == v.groups[index + 1].provider {
            10.
        } else {
            38.
        };
        assert_eq!(pair[1].top - pair[0].bottom, gap);
    }
    for group in &v.groups {
        assert_eq!(group.forecast_lines.len(), 1);
        assert!(!group.forecast_tooltip.is_empty());
        assert_eq!(group_usage_height(group, 900.), 60.);
    }
}
#[test]
fn r10_zero_window_dash_has_neutral_limit_color_unless_paused() {
    let mut state = DashboardState::default();
    let mut v = view(&mut state);
    v.groups.truncate(1);
    v.groups[0].windows[0].remaining_pct = 0;
    for paused in [false, true] {
        v.groups[0].paused = paused;
        let scene = Scene::build(&v, &state, [1320., 960.], &Metrics::default());
        let limit = scene
            .draw
            .iter()
            .filter(|d| {
                matches!(
                    d,
                    Draw::Line {
                        color: Color::ChipBg(v2::Tone::Limit),
                        dash: Some([4., 3.]),
                        ..
                    }
                )
            })
            .count();
        assert_eq!(limit, usize::from(!paused));
    }
}
#[test]
fn r10_client_number_column_is_fixed_and_does_not_share_session_label_box() {
    for flat in [false, true] {
        for width in [640., 714., 900., 1100.] {
            let cols = columns(width, flat);
            assert_eq!(
                cols.iter().find(|c| c.0 == SortKey::Client).unwrap().2,
                172.
            );
            assert!(cols.iter().map(|c| c.2).sum::<f32>() <= width);
        }
    }
    let mut state = DashboardState::default();
    let v = view(&mut state);
    let scene = Scene::build(&v, &state, [1320., 960.], &Metrics::default());
    for row in &v.flat {
        let suffix = format!(" · {}", row.short_id);
        let labels: Vec<_> = scene
            .draw
            .iter()
            .filter_map(|d| {
                if let Draw::Text { rect, measure, .. } = d {
                    Some((*rect, measure.text.as_str()))
                } else {
                    None
                }
            })
            .collect();
        // Fixture short ids can collide. Match this actual row, not the first
        // identical suffix elsewhere in the table.
        let top = scene
            .session_rows
            .iter()
            .find(|r| r.id == row.id)
            .unwrap()
            .rect
            .top
            + 7.;
        let id = labels
            .iter()
            .find(|(r, text)| *text == suffix && r.top == top)
            .unwrap()
            .0;
        assert!(width(id) > 0.);
        let client = labels
            .iter()
            .find(|(r, text)| *text == row.client && r.top == id.top)
            .unwrap()
            .0;
        assert!(
            (client.right - id.left).abs() < 0.01,
            "number follows measured client width"
        );
        let model = labels
            .iter()
            .find(|(r, text)| *text == row.model && r.top == id.top)
            .unwrap()
            .0;
        assert!(
            model.left - id.right >= 8.,
            "session id must remain separate from the next column"
        );
        assert!(
            labels
                .iter()
                .any(|(r, text)| *text == row.label && r.top == top && r.right <= id.left)
        );
    }
}
#[test]
fn r10_offline_keeps_data_text_full_contrast_and_disables_every_control() {
    let mut state = DashboardState::default();
    let mut v = view(&mut state);
    v.connection.core_ok = false;
    let scene = Scene::build(&v, &state, [1320., 960.], &Metrics::default());
    assert!(scene.targets.iter().all(|h| !h.enabled));
    assert!(
        scene
            .accessibility
            .iter()
            .filter(|n| n.target.is_some())
            .all(|n| !n.enabled)
    );
    let mut alpha = 1.;
    let names: std::collections::BTreeSet<_> = v.groups.iter().map(|g| g.name.as_str()).collect();
    let mut checked = 0;
    for draw in &scene.draw {
        match draw {
            Draw::Alpha(value) => alpha = *value,
            Draw::Text {
                measure,
                color: Color::Text,
                ..
            } if names.contains(measure.text.as_str()) => {
                assert_eq!(alpha, 1.);
                checked += 1;
            }
            _ => {}
        }
    }
    assert_eq!(checked, v.groups.len());
}

#[test]
fn r101_client_number_stays_adjacent_for_long_clients_at_narrow_and_wide_sizes() {
    for client in [
        "Codex CLI",
        "A very long custom client label that must be ellipsized",
    ] {
        let mut state = DashboardState::default();
        let mut v = view(&mut state);
        for row in &mut v.flat {
            row.client = client.into();
        }
        for group in &mut v.groups {
            for row in &mut group.rows {
                row.client = client.into();
            }
        }
        for size in [[1024., 640.], [1320., 960.]] {
            let scene = Scene::build(&v, &state, size, &Metrics::default());
            let labels: Vec<_> = scene
                .draw
                .iter()
                .filter_map(|d| match d {
                    Draw::Text { rect, measure, .. } => Some((*rect, measure.text.as_str())),
                    _ => None,
                })
                .collect();
            let mut checked = 0;
            for row in &v.flat {
                let suffix = format!(" · {}", row.short_id);
                let top = scene
                    .session_rows
                    .iter()
                    .find(|r| r.id == row.id)
                    .unwrap()
                    .rect
                    .top
                    + 7.;
                if let Some((id, _)) = labels
                    .iter()
                    .find(|(r, text)| *text == suffix && r.top == top)
                {
                    let (name, _) = labels
                        .iter()
                        .find(|(r, text)| *text == client && r.top == id.top)
                        .unwrap();
                    assert!((name.right - id.left).abs() < 0.01);
                    assert!(width(*name) > 0. && width(*id) > 0.);
                    assert!(id.right <= size[0]);
                    checked += 1;
                }
            }
            assert!(checked > 0);
        }
    }
}

#[test]
fn r101_unknown_counter_notice_is_once_in_reserved_bottom_row() {
    let mut state = DashboardState::default();
    let mut data = fixtures::snapshot();
    for unknown in [false, true] {
        for s in &mut data.sessions.sessions {
            s.counters_complete = !unknown;
        }
        let v = m::project(&data, &mut state, &fixtures::clock());
        assert_eq!(v.counters_unknown, unknown);
        for size in [[1024., 640.], [1320., 960.]] {
            let scene = Scene::build(&v, &state, size, &Metrics::default());
            let notices: Vec<_> = scene
                .draw
                .iter()
                .filter_map(|draw| match draw {
                    Draw::Text { rect, measure, .. }
                        if measure.text.contains("오늘 요청 수 확인 전") =>
                    {
                        Some((*rect, measure.text.as_str()))
                    }
                    _ => None,
                })
                .collect();
            let semantic_notices: Vec<_> = scene
                .accessibility
                .iter()
                .filter(|node| node.name.contains("오늘 요청 수 확인 전"))
                .collect();
            assert_eq!(notices.len(), usize::from(unknown));
            assert_eq!(semantic_notices.len(), usize::from(unknown));
            if unknown {
                let (bounds, text) = notices[0];
                assert!(bounds.bottom <= size[1]);
                let table = scene
                    .content
                    .iter()
                    .find(|r| r.region == ScrollRegion::Table)
                    .unwrap();
                assert!(bounds.top >= table.viewport.bottom);
                let node = semantic_notices[0];
                assert_eq!(node.key, "sessions:counters-unknown");
                assert_eq!(node.parent.as_deref(), Some("sessions:table"));
                assert_eq!(node.role, Role::Text);
                assert_eq!(node.name, text);
                assert_eq!(node.rect, bounds);
                assert!(node.target.is_none() && !node.hidden);
            }
        }
    }
}

#[test]
fn r19_empty_guidance_and_global_excluded_rows_have_separate_nonoverlapping_geometry() {
    let mut data = fixtures::snapshot();
    data.sessions.sessions.clear();
    let mut state = DashboardState::default();
    let mut v = m::project(&data, &mut state, &fixtures::clock());
    v.provider_usage.clear();
    assert_eq!(v.excluded_rows.len(), 2);
    for size in [[1320., 1600.], [1024., 1600.]] {
        let scene = Scene::build(&v, &state, size, &Metrics::default());
        let button = scene
            .targets
            .iter()
            .find(|h| h.target == Target::Today)
            .unwrap();
        let label = crate::i18n::format("배정 안 함 ({0})", &[v.excluded_rows.len().to_string()]);
        let heading = scene
            .draw
            .iter()
            .find_map(|d| match d {
                Draw::Text { rect, measure, .. } if measure.text == label => Some(*rect),
                _ => None,
            })
            .unwrap();
        assert!(
            button.rect.bottom <= heading.top,
            "empty guidance must end before the global group"
        );
        let rows: Vec<_> = scene
            .accessibility
            .iter()
            .filter(|n| n.key.starts_with("excluded:"))
            .collect();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|n| n.rect.top >= heading.bottom));
        let mut ordered: Vec<_> = rows.iter().map(|n| n.rect).collect();
        ordered.sort_by(|a, b| a.top.total_cmp(&b.top));
        assert!(ordered[0].bottom <= ordered[1].top);
        assert!(scene.session_rows.is_empty());
    }
}

#[test]
fn r27_inventory_is_quiet_near_quota_and_accessible_on_dashboard() {
    for language in [crate::i18n::UiLanguage::Ko, crate::i18n::UiLanguage::En] {
        crate::i18n::with_language(language, || {
            let clock = fixtures::clock();
            for inventory in [
                serde_json::json!(null),
                serde_json::json!({"state":"fresh","observed_at":clock.utc().to_rfc3339(),"available_count":0,"grants":[],"refusal":"no_credits"}),
                serde_json::json!({"state":"fresh","observed_at":clock.utc().to_rfc3339(),"available_count":7,"grants":[],"refusal":"incomplete"}),
                serde_json::json!({"state":"stale","observed_at":clock.utc().to_rfc3339(),"available_count":3,"grants":[],"refusal":"stale"}),
            ] {
                let wire = serde_json::json!({"accounts":[{"id":"cx-a","provider":"codex","label":"very-long-synthetic-account-name ".repeat(20),"email":"sample@example.invalid","user_state":"active","health":{"kind":"ready"},"pool_eligible":true,"reset_credits":inventory}]});
                let mut data = fixtures::snapshot();
                data.accounts = v2::project(&wire.to_string(), clock.utc().into()).unwrap();
                data.sessions.sessions.retain(|s| s.account == "cx-a");
                for tab in [Tab::Overview, Tab::Usage] {
                    let mut state = DashboardState {
                        tab,
                        grouped: true,
                        range: Range::All,
                        ..Default::default()
                    };
                    let mut v = m::project(&data, &mut state, &clock);
                    v.provider_usage.clear();
                    assert!(!v.groups[0].reset_credits.can_use);
                    assert_eq!(
                        v.groups[0].reset_credits.text,
                        v.usage[0].reset_credits.text
                    );
                    for size in [[1024., 640.], [1320., 960.]] {
                        let scene = Scene::build(&v, &state, size, &Metrics::default());
                        let nodes: Vec<_> = scene
                            .accessibility
                            .iter()
                            .filter(|n| {
                                n.key.ends_with("reset-credits:cx-a")
                                    || n.key == "chart:cx-a:reset-credits"
                            })
                            .collect();
                        assert!(!nodes.is_empty());
                        for node in nodes {
                            assert_eq!(node.role, Role::Text);
                            assert!(node.target.is_none());
                            assert!(node.rect.left >= 0. && node.rect.right <= size[0]);
                            assert!(node.name.contains(&v.groups[0].reset_credits.text));
                        }
                        assert!(!scene.accessibility.iter().any(|node| matches!(
                            node.target,
                            Some(Target::OpenTrayResetCredits(_))
                        )));
                        assert!(
                            !scene
                                .accessibility
                                .iter()
                                .any(|node| { node.key.contains(":reset-credits:control:") })
                        );
                    }
                }
            }
        });
    }
}

#[test]
fn r27_reset_cta_requires_actual_exhaustion_and_actionable_nonzero_or_unknown_count() {
    for language in [crate::i18n::UiLanguage::Ko, crate::i18n::UiLanguage::En] {
        crate::i18n::with_language(language, || {
            for tab in [Tab::Overview, Tab::Usage] {
                for (provider, count, allowed, remaining, expected) in [
                    ("claude", Some(2), true, Some(0), false),
                    ("codex", Some(2), true, Some(50), false),
                    ("codex", Some(2), true, None, false),
                    ("codex", Some(2), true, Some(0), true),
                    ("codex", None, true, Some(0), true),
                    ("codex", Some(0), true, Some(0), false),
                    ("codex", Some(2), false, Some(0), false),
                    ("codex", None, false, Some(0), false),
                ] {
                    let mut state = DashboardState {
                        tab,
                        grouped: true,
                        range: Range::All,
                        ..Default::default()
                    };
                    let mut v = view(&mut state);
                    let mut group = v
                        .groups
                        .iter()
                        .find(|g| g.provider == "codex")
                        .unwrap()
                        .clone();
                    let mut tile = v.usage.iter().find(|t| t.id == group.id).unwrap().clone();
                    let id = group.id.clone();
                    let windows = remaining
                        .map(|remaining_pct| m::AccountUsageWindow {
                            label: "synthetic actual window".into(),
                            remaining: format!("{remaining_pct}%"),
                            reset: "synthetic reset".into(),
                            remaining_pct,
                            pace_remaining: None,
                            goal: None,
                            credit_paces: vec![],
                        })
                        .into_iter()
                        .collect::<Vec<_>>();
                    group.provider = provider.into();
                    tile.provider = provider.into();
                    group.windows = windows.clone();
                    tile.windows = windows;
                    group.reset_credit_count = count;
                    tile.reset_credit_count = count;
                    group.reset_credit_allowed = allowed;
                    tile.reset_credit_allowed = allowed;
                    // Stale/count-only inventories may enter the refresh flow: the
                    // old display-only can_use flag must not gate this entry point.
                    group.reset_credits.can_use = false;
                    tile.reset_credits.can_use = false;
                    group.reset_credits.text = "synthetic quiet reset inventory".into();
                    group.reset_credits.tooltip = group.reset_credits.text.clone();
                    tile.reset_credits = group.reset_credits.clone();
                    group.rows.clear();
                    group.collapsed = false;
                    v.groups = vec![group];
                    v.usage = vec![tile];
                    v.provider_usage.clear();
                    v.excluded_rows.clear();
                    for size in [[1024., 960.], [1320., 960.]] {
                        let scene = Scene::build(&v, &state, size, &Metrics::default());
                        let actions: Vec<_> = scene
                            .accessibility
                            .iter()
                            .filter(|node| {
                                node.target == Some(Target::OpenTrayResetCredits(id.clone()))
                            })
                            .collect();
                        assert_eq!(
                            actions.len(),
                            usize::from(expected),
                            "{tab:?} {provider} {count:?} {allowed} {remaining:?}"
                        );
                        if let Some(action) = actions.first() {
                            let label = match count {
                                Some(count) => {
                                    crate::i18n::format("리셋권 확인 ({0}개)", &[count.to_string()])
                                }
                                None => crate::i18n::static_text("리셋권 확인").into(),
                            };
                            assert_eq!(action.name, label);
                            assert_eq!(action.role, Role::Button);
                            assert!(action.rect.left >= 0. && action.rect.right <= size[0]);
                            assert_eq!(
                                scene
                                    .targets
                                    .iter()
                                    .filter(|hit| hit.target
                                        == Target::OpenTrayResetCredits(id.clone()))
                                    .count(),
                                1
                            );
                        }
                        let reset_lines: Vec<_> = scene
                            .accessibility
                            .iter()
                            .filter(|node| {
                                node.role == Role::Text && node.key.contains("reset-credits")
                            })
                            .collect();
                        assert_eq!(reset_lines.len(), usize::from(provider == "codex"));
                        if provider == "claude" {
                            assert!(!scene.draw.iter().any(|draw| matches!(draw, Draw::Text { measure, .. } if measure.text == "synthetic quiet reset inventory")));
                        }
                        assert!(!scene.accessibility.iter().any(|node| {
                            node.key.contains(":reset-credits:control:OpenTrayAccount")
                        }));
                        assert!(scene.accessibility.len() <= history::SCENE_NODE_BUDGET);
                    }
                }
            }
        });
    }
}

#[test]
fn r27_reset_card_height_and_node_reservation_follow_only_visible_reset_geometry() {
    for tab in [Tab::Overview, Tab::Usage] {
        let mut state = DashboardState {
            tab,
            grouped: true,
            range: Range::All,
            ..Default::default()
        };
        let mut v = view(&mut state);
        let mut group = v
            .groups
            .iter()
            .find(|g| g.provider == "codex")
            .unwrap()
            .clone();
        let mut tile = v.usage.iter().find(|t| t.id == group.id).unwrap().clone();
        group.rows.clear();
        group.collapsed = false;
        group.windows = vec![
            m::AccountUsageWindow {
                label: "primary".into(),
                remaining: "50%".into(),
                reset: "later".into(),
                remaining_pct: 50,
                pace_remaining: None,
                goal: None,
                credit_paces: vec![],
            },
            m::AccountUsageWindow {
                label: "secondary".into(),
                remaining: "50%".into(),
                reset: "later".into(),
                remaining_pct: 50,
                pace_remaining: None,
                goal: None,
                credit_paces: vec![],
            },
        ];
        tile.windows = group.windows.clone();
        group.reset_credits.text = "quiet inventory".into();
        group.reset_credits.tooltip = group.reset_credits.text.clone();
        tile.reset_credits = group.reset_credits.clone();
        group.reset_credit_count = Some(2);
        tile.reset_credit_count = Some(2);
        group.reset_credit_allowed = true;
        tile.reset_credit_allowed = true;
        v.groups = vec![group];
        v.usage = vec![tile];
        v.provider_usage.clear();
        v.excluded_rows.clear();
        let metrics = Metrics::default();
        let build = |v: &m::DashboardView| Scene::build(v, &state, [1320., 1600.], &metrics);
        let card_height = |scene: &Scene| {
            scene
                .draw
                .iter()
                .find_map(|draw| match draw {
                    Draw::Stroke {
                        rect,
                        color: Color::GroupBorder,
                        radius,
                        ..
                    } if *radius == 6. => Some(height(*rect)),
                    _ => None,
                })
                .unwrap()
        };
        v.groups[0].provider = "claude".into();
        v.usage[0].provider = "claude".into();
        let claude = build(&v);
        // Even a nonempty unsupported display model reserves no reset space.
        v.groups[0].reset_credits.text.clear();
        v.usage[0].reset_credits.text.clear();
        let empty_claude = build(&v);
        assert_eq!(card_height(&claude), card_height(&empty_claude));
        assert_eq!(claude.accessibility.len(), empty_claude.accessibility.len());
        v.groups[0].provider = "codex".into();
        v.usage[0].provider = "codex".into();
        v.groups[0].reset_credits.text = "quiet inventory".into();
        v.usage[0].reset_credits.text = "quiet inventory".into();
        let quiet = build(&v);
        assert!(card_height(&quiet) > card_height(&claude));
        assert_eq!(quiet.accessibility.len(), claude.accessibility.len() + 1);
        // Exhausting a secondary actual window must offer the same single CTA.
        v.groups[0].windows[1].remaining_pct = 0;
        v.usage[0].windows[1].remaining_pct = 0;
        let limited = build(&v);
        assert_eq!(card_height(&limited), card_height(&quiet) + 28.);
        assert_eq!(limited.accessibility.len(), quiet.accessibility.len() + 1);
        assert_eq!(
            limited
                .accessibility
                .iter()
                .filter(|node| matches!(node.target, Some(Target::OpenTrayResetCredits(_))))
                .count(),
            1
        );
        v.groups[0].reset_credit_count = Some(0);
        v.usage[0].reset_credit_count = Some(0);
        let zero = build(&v);
        assert_eq!(card_height(&zero), card_height(&quiet));
        assert_eq!(zero.accessibility.len(), quiet.accessibility.len());
    }
}

#[test]
fn reset_credit_pace_markers_draw_after_white_and_expose_hover_tooltips() {
    for language in [crate::i18n::UiLanguage::Ko, crate::i18n::UiLanguage::En] {
        crate::i18n::with_language(language, || {
            let mut state = DashboardState {
                tab: Tab::Overview,
                grouped: true,
                range: Range::All,
                ..Default::default()
            };
            let mut v = view(&mut state);
            v.provider_usage.clear();
            v.groups.retain(|group| group.provider == "codex");
            v.groups.truncate(1);
            let group = &mut v.groups[0];
            group.collapsed = false;
            group.relogin_reason.clear();
            group.windows = vec![m::AccountUsageWindow {
                label: "weekly".into(),
                remaining: "50%".into(),
                reset: "synthetic reset".into(),
                remaining_pct: 50,
                pace_remaining: Some(0.5),
                goal: Some(crate::weekly_goal::Pace {
                    fraction: 0.5,
                    tooltip: "my weekly goal".into(),
                }),
                credit_paces: vec![
                    v2::CreditPace {
                        fraction: 0.5,
                        tooltip: "synthetic first reset credit pace".into(),
                    },
                    v2::CreditPace {
                        fraction: 0.75,
                        tooltip: "synthetic second reset credit pace".into(),
                    },
                ],
            }];
            for size in [[1024., 640.], [1320., 960.]] {
                let scene = Scene::build(&v, &state, size, &Metrics::default());
                let white = scene
                    .draw
                    .iter()
                    .position(|draw| {
                        matches!(
                            draw,
                            Draw::Fill {
                                color: Color::PaceTick,
                                ..
                            }
                        )
                    })
                    .expect("the existing white marker remains visible");
                let credits: Vec<_> = scene
                    .draw
                    .iter()
                    .enumerate()
                    .filter_map(|(index, draw)| {
                        matches!(
                            draw,
                            Draw::Fill {
                                color: Color::CreditTick,
                                ..
                            }
                        )
                        .then_some(index)
                    })
                    .collect();
                assert_eq!(credits.len(), 2);
                assert!(credits.iter().all(|index| *index > white));
                for text in [
                    "my weekly goal\nsynthetic first reset credit pace",
                    "synthetic second reset credit pace",
                ] {
                    let tip = scene
                        .tooltips
                        .iter()
                        .find(|tip| tip.text == text)
                        .expect("credit marker registers a hover region");
                    assert_eq!(
                        scene.tooltip_at(
                            (tip.rect.left + tip.rect.right) / 2.,
                            (tip.rect.top + tip.rect.bottom) / 2.,
                        ),
                        Some(text),
                        "marker hover must win actual scene lookup"
                    );
                }
            }
        });
    }
}
