use super::*;

fn ts(raw: &str) -> UtcTimestamp {
    UtcTimestamp::parse(raw).expect("valid utc z timestamp")
}

fn inst(name: &str) -> InstallationKey {
    InstallationKey {
        tenant: "ten_01J00000000000000000000001".into(),
        installation: name.into(),
        seller: "seller-a".into(),
        environment: "test".into(),
    }
}

#[test]
fn window_validation_and_single_call_blocks_retirement() {
    assert_eq!(
        ObservationWindow::new(ts("2026-12-28T00:00:00Z"), ts("2026-12-28T00:00:00Z")),
        Err(ProblemCode::ValidationInvalid)
    );
    let window = ObservationWindow::new(ts("2026-12-28T00:00:00Z"), ts("2026-12-28T01:00:00Z"))
        .expect("window");
    let monitor = LegacyRouteMonitor::new(window);
    let main = inst("inst-main");
    let rare = inst("inst-rare");

    // Fail-closed when zero installations are registered.
    assert!(matches!(
        monitor.evaluate_retirement(ts("2026-12-28T01:00:00Z")),
        Ok(RetirementDecision::Blocked {
            seller_routes_only: false,
            reason: RetirementBlockReason::UnconfirmedInstallation,
            ..
        })
    ));

    monitor.confirm_updated(main);
    monitor.register_installation(rare.clone());

    // Incomplete window blocks even at zero calls.
    assert!(matches!(
        monitor.evaluate_retirement(ts("2026-12-28T00:59:59Z")),
        Ok(RetirementDecision::Blocked {
            reason: RetirementBlockReason::WindowIncomplete,
            ..
        })
    ));

    // Unconfirmed installation blocks after window ends even at zero calls.
    assert!(matches!(
        monitor.evaluate_retirement(ts("2026-12-28T01:00:00Z")),
        Ok(RetirementDecision::Blocked {
            reason: RetirementBlockReason::UnconfirmedInstallation,
            blocking,
            ..
        }) if blocking.len() == 1 && blocking[0].installation == rare
    ));

    // Out-of-window timestamp is rejected.
    assert_eq!(
        monitor.record_call(&rare, LegacyRoute::Facts, ts("2026-12-28T01:00:01Z")),
        Err(ProblemCode::ValidationInvalid)
    );

    // One single legacy call blocks retirement even after confirmation.
    monitor.confirm_updated(rare.clone());
    monitor
        .record_call(&rare, LegacyRoute::CursorAck, ts("2026-12-28T00:59:59Z"))
        .expect("record");
    assert_eq!(monitor.total_calls(), 1);
    assert_eq!(monitor.count(&rare, LegacyRoute::CursorAck), 1);
    assert_eq!(monitor.last_seen(), Some(ts("2026-12-28T00:59:59Z")));
    assert!(matches!(
        monitor.evaluate_retirement(ts("2026-12-28T01:00:00Z")),
        Ok(RetirementDecision::Blocked {
            seller_routes_only: false,
            reason: RetirementBlockReason::LegacyRouteObserved,
            blocking,
            ..
        }) if blocking.len() == 1
            && blocking[0].installation == rare
            && blocking[0].route_counts == ["0", "0", "1"]
            && blocking[0].total_calls == "1"
    ));
}

#[test]
fn clean_window_with_all_installations_confirmed_allows_switch() {
    let window = ObservationWindow::new(ts("2026-12-28T02:00:00Z"), ts("2026-12-28T03:00:00Z"))
        .expect("window");
    let monitor = LegacyRouteMonitor::new(window);
    monitor.confirm_updated(inst("inst-main"));
    monitor.confirm_updated(inst("inst-rare"));
    assert!(matches!(
        monitor.evaluate_retirement(ts("2026-12-28T03:00:00Z")),
        Ok(RetirementDecision::Allowed {
            seller_routes_only: true,
            installations_checked: 2,
            routes_checked: 3,
            ..
        })
    ));
}

#[test]
fn request_matching_covers_exact_three_historical_routes() {
    assert_eq!(
        LegacyRoute::from_request("GET", "/api/v1/aifina/facts"),
        Some(LegacyRoute::Facts)
    );
    assert_eq!(
        LegacyRoute::from_request("GET", "/api/v1/aifina/reconciliation/account-62"),
        Some(LegacyRoute::Balance)
    );
    assert_eq!(
        LegacyRoute::from_request("POST", "/api/v1/aifina/cursors/ack"),
        Some(LegacyRoute::CursorAck)
    );
    assert_eq!(
        LegacyRoute::from_request("POST", "/api/v1/aifina/facts"),
        None
    );
    assert_eq!(
        LegacyRoute::from_request("GET", "/api/v1/aifina/cursors/ack"),
        None
    );
    assert_eq!(
        LegacyRoute::from_request("GET", "/billium/v1/sellers/seller-a/accounting/facts"),
        None
    );
}
