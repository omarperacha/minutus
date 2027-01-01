use super::*;
use crate::SteeringDispatch;

#[test]
fn steer_or_stop_before_owner_entry_fences_old_pass() -> TestResult {
    for stop in [false, true] {
        let (fixture, mut store) = Fixture::begin()?;
        let mut broker = fixture.reopen()?;
        assert!(store.bind_steering_pass(&fixture.scope, 0, "old")?);
        let SteeringDispatch::Current(old) = broker.steering_dispatch(fixture.scope.clone())?
        else {
            return Err("pass binding missing".into());
        };
        if stop {
            store.stop_registered_steering_task(&fixture.scope.task_id)?;
        } else {
            assert_eq!(
                fixture.send(&mut store, "new", "clarification")?.outcome,
                accepted(1, "new")
            );
        }
        assert!(
            broker
                .enter_steering_owner_window(&old, "stale-window".into())?
                .is_none()
        );
        assert!(matches!(
            broker.steering_dispatch(fixture.scope.clone())?,
            SteeringDispatch::Stale
        ));
    }
    Ok(())
}

#[test]
fn owner_wins_exclusion_then_stop_preserves_original_in_flight_settlement() -> TestResult {
    let (fixture, mut store) = Fixture::begin()?;
    let mut broker = fixture.reopen()?;
    assert!(store.bind_steering_pass(&fixture.scope, 0, "old")?);
    let SteeringDispatch::Current(old) = broker.steering_dispatch(fixture.scope.clone())? else {
        return Err("pass binding missing".into());
    };
    let window = broker
        .enter_steering_owner_window(&old, "window".into())?
        .ok_or("owner denied")?;
    assert_eq!(
        fixture.send(&mut store, "draft", "retain me")?.outcome,
        SteeringOutcome::OperationUnavailable
    );
    assert!(store.steering_turns(&fixture.scope)?.is_empty());
    assert!(!store.bind_steering_pass(&fixture.scope, 0, "while-owned")?);
    assert!(!store.finish_steering_task(&fixture.scope, 0, "old", &fixture.answer())?);
    assert!(store.stop_steering_task(&fixture.scope)?);
    let mut settled = fixture.snapshot.clone();
    settled.messages.push(fixture.answer());
    assert!(
        store
            .append_conversation_suffix(&settled, 0, None, None)
            .is_err()
    );
    broker.append_conversation_suffix(&settled, 0, Some(&fixture.scope.task_id), None)?;
    broker.leave_steering_owner_window(window)?;
    assert_eq!(
        fixture.retry(&mut store, "draft", "retain me")?.outcome,
        SteeringOutcome::Closed(SteeringTaskState::Stopped)
    );
    assert_eq!(fixture.messages(&store)?.len(), 1);
    Ok(())
}

#[test]
fn draft_retries_after_the_unqualified_owner_returns() -> TestResult {
    let (fixture, mut store) = Fixture::begin()?;
    assert!(store.bind_steering_pass(&fixture.scope, 0, "pass")?);
    let SteeringDispatch::Current(pass) = store.steering_dispatch(fixture.scope.clone())? else {
        return Err("pass binding missing".into());
    };
    let window = store
        .enter_steering_owner_window(&pass, "window".into())?
        .ok_or("owner denied")?;
    assert_eq!(
        fixture.send(&mut store, "draft", "keep")?.outcome,
        SteeringOutcome::OperationUnavailable
    );
    store.leave_steering_owner_window(window)?;
    assert_eq!(
        fixture.retry(&mut store, "draft", "keep")?.outcome,
        SteeringOutcome::Accepted {
            revision: 1,
            message_id: MessageId("unused-candidate".into()),
        }
    );
    Ok(())
}

#[test]
fn crash_before_entry_is_distinct_from_a_lost_owner_receipt() -> TestResult {
    for entered in [false, true] {
        let (fixture, mut store) = Fixture::begin()?;
        assert!(store.bind_steering_pass(&fixture.scope, 0, "old")?);
        if entered {
            let SteeringDispatch::Current(pass) = store.steering_dispatch(fixture.scope.clone())?
            else {
                return Err("pass binding missing".into());
            };
            assert!(
                store
                    .enter_steering_owner_window(&pass, "lost-receipt".into())?
                    .is_some()
            );
        }
        drop(store);
        let mut store = fixture.reopen()?;
        assert_eq!(store.recover_steering_after_restart()?, 1);
        assert_eq!(store.recover_steering_after_restart()?, 0);
        let next = store.continue_steering_task(&fixture.scope, RequestId("next".into()))?;
        let effects = store.steering_effects(&next)?;
        if entered {
            assert_eq!(effects.len(), 1);
            assert_eq!(effects[0].attempt_id, "lost-receipt");
            assert_eq!(effects[0].disposition, EffectDisposition::Unresolved);
        } else {
            assert!(effects.is_empty());
        }
        assert!(store.bind_steering_pass(&next, 0, "new")?);
        let dispatch = store.steering_dispatch(next)?;
        if entered {
            assert!(matches!(dispatch, SteeringDispatch::Stale));
        } else if let SteeringDispatch::Current(pass) = dispatch {
            assert!(
                store
                    .enter_steering_owner_window(&pass, "next-owner".into())?
                    .is_some()
            );
        } else {
            return Err("next pass binding missing".into());
        }
    }
    Ok(())
}

#[test]
fn owner_entry_and_send_contend_across_database_handles() -> TestResult {
    let (fixture, mut store) = Fixture::begin()?;
    let mut broker = fixture.reopen()?;
    assert!(store.bind_steering_pass(&fixture.scope, 0, "pass")?);
    let SteeringDispatch::Current(pass) = broker.steering_dispatch(fixture.scope.clone())? else {
        return Err("pass binding missing".into());
    };
    let barrier = Barrier::new(2);
    let (receipt, window) = thread::scope(|threads| {
        let owner = threads.spawn(|| {
            barrier.wait();
            broker.enter_steering_owner_window(&pass, "contender".into())
        });
        barrier.wait();
        let receipt = fixture.send(&mut store, "race", "draft")?;
        let window = owner
            .join()
            .map_err(|_| StorageError::InvalidRecord("owner thread panicked"))??;
        Ok::<_, StorageError>((receipt, window))
    })?;
    if let Some(window) = window {
        assert_eq!(receipt.outcome, SteeringOutcome::OperationUnavailable);
        broker.leave_steering_owner_window(window)?;
    } else {
        assert_eq!(receipt.outcome, accepted(1, "race"));
    }
    Ok(())
}

#[test]
fn unverified_settlement_remains_unresolved_after_owner_returns() -> TestResult {
    let (fixture, mut store) = Fixture::begin()?;
    assert!(store.bind_steering_pass(&fixture.scope, 0, "pass")?);
    let SteeringDispatch::Current(pass) = store.steering_dispatch(fixture.scope.clone())? else {
        return Err("pass binding missing".into());
    };
    let window = store
        .enter_steering_owner_window(&pass, "no-confirmation".into())?
        .ok_or("owner denied")?;
    store.note_steering_owner_uncertainty(&fixture.scope.task_id)?;
    store.leave_steering_owner_window(window)?;
    assert!(store.stop_steering_task(&fixture.scope)?);
    let next = store.continue_steering_task(&fixture.scope, RequestId("next".into()))?;
    assert!(store.bind_steering_pass(&next, 0, "fresh")?);
    assert!(matches!(
        store.steering_dispatch(next.clone())?,
        SteeringDispatch::Stale
    ));
    assert_eq!(
        store.steering_effects(&next)?[0].disposition,
        EffectDisposition::Unresolved
    );
    Ok(())
}

#[test]
fn saved_artifact_without_a_committed_owner_receipt_remains_unresolved() -> TestResult {
    let (fixture, mut store) = Fixture::begin()?;
    assert!(store.bind_steering_pass(&fixture.scope, 0, "pass")?);
    let SteeringDispatch::Current(pass) = store.steering_dispatch(fixture.scope.clone())? else {
        return Err("pass binding missing".into());
    };
    let window = store
        .enter_steering_owner_window(&pass, "save-window".into())?
        .ok_or("window unavailable")?;
    let attempt = store
        .admit_steering_artifact_save(
            &window,
            "known-target".into(),
            "bound-destination",
            "bound-bytes",
        )?
        .ok_or("save unavailable")?;
    let fixture_file = fixture.directory.path().join("created.txt");
    std::fs::write(&fixture_file, "synthetic publication")?;
    store.connection.execute_batch(
        "CREATE TEMP TRIGGER fail_verified BEFORE UPDATE ON steering_effects
         WHEN NEW.disposition='verified' BEGIN SELECT RAISE(ABORT, 'lost receipt'); END;",
    )?;
    assert!(store.verify_steering_artifact_save(&attempt).is_err());
    assert!(fixture_file.is_file());
    drop(store);

    let mut store = fixture.reopen()?;
    assert_eq!(store.recover_steering_after_restart()?, 1);
    let next = store.continue_steering_task(&fixture.scope, RequestId("continue".into()))?;
    let effects = store.steering_effects(&next)?;
    assert!(
        effects
            .iter()
            .any(|effect| effect.owner == "skill-artifact-save"
                && effect.attempt_id == "known-target"
                && effect.disposition == EffectDisposition::Unresolved)
    );
    assert!(
        !store
            .steering_turns(&next)?
            .iter()
            .any(|turn| turn.progress.worked_on)
    );
    Ok(())
}

#[test]
fn failed_uncertainty_write_cannot_be_erased_by_owner_return() -> TestResult {
    let (fixture, mut store) = Fixture::begin()?;
    assert!(store.bind_steering_pass(&fixture.scope, 0, "pass")?);
    let SteeringDispatch::Current(pass) = store.steering_dispatch(fixture.scope.clone())? else {
        return Err("pass binding missing".into());
    };
    let window = store
        .enter_steering_owner_window(&pass, "owner".into())?
        .ok_or("owner denied")?;
    store.connection.execute_batch(
        "CREATE TEMP TRIGGER fail_owner_receipt BEFORE INSERT ON steering_effects
         BEGIN SELECT RAISE(ABORT, 'uncertainty write fault'); END;",
    )?;
    assert!(
        store
            .note_steering_owner_uncertainty(&fixture.scope.task_id)
            .is_err()
    );
    store
        .connection
        .execute_batch("DROP TRIGGER fail_owner_receipt")?;
    store.leave_steering_owner_window(window)?;
    assert_eq!(
        store.steering_effects(&fixture.scope)?[0].disposition,
        EffectDisposition::Unresolved
    );
    Ok(())
}
