use std::{error::Error, path::PathBuf, sync::Barrier, thread};

use ipc_types::{Conversation, Message, MessagePart, MessageRole};
use tempfile::TempDir;

use super::*;
use crate::Project;

const NOW: &str = "2026-08-14T12:00:00Z";
type TestResult = Result<(), Box<dyn Error>>;

struct Fixture {
    directory: TempDir,
    path: PathBuf,
    scope: SteeringScope,
    snapshot: Conversation,
}

impl Fixture {
    fn begin() -> Result<(Self, ApplicationStore), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("app.sqlite3");
        let mut store = ApplicationStore::open(&path)?;
        let scope = SteeringScope {
            project_id: ProjectId("project".into()),
            conversation_id: ConversationId("chat".into()),
            task_id: RequestId("task".into()),
        };
        let snapshot = Conversation {
            id: scope.conversation_id.clone(),
            project_id: scope.project_id.clone(),
            title: "Chat".into(),
            messages: Vec::new(),
            created_at: NOW.into(),
            updated_at: NOW.into(),
        };
        store.save_project(&Project {
            id: scope.project_id.clone(),
            name: "Project".into(),
            created_at: NOW.into(),
            updated_at: NOW.into(),
        })?;
        store.save_conversation(&snapshot)?;
        store.begin_steering_task(&scope)?;
        Ok((
            Self {
                directory,
                path,
                scope,
                snapshot,
            },
            store,
        ))
    }

    fn reopen(&self) -> Result<ApplicationStore, StorageError> {
        ApplicationStore::open(&self.path)
    }

    fn send(
        &self,
        store: &mut ApplicationStore,
        id: &str,
        text: &str,
    ) -> Result<SteeringReceipt, StorageError> {
        store.accept_steering_turn(&self.scope, id, text, &MessageId(format!("user-{id}")), NOW)
    }

    fn retry(
        &self,
        store: &mut ApplicationStore,
        id: &str,
        text: &str,
    ) -> Result<SteeringReceipt, StorageError> {
        store.accept_steering_turn(
            &self.scope,
            id,
            text,
            &MessageId("unused-candidate".into()),
            NOW,
        )
    }

    fn answer(&self) -> Message {
        Message {
            id: MessageId("answer".into()),
            conversation_id: self.scope.conversation_id.clone(),
            role: MessageRole::Assistant,
            parts: vec![MessagePart::Text {
                text: "Complete".into(),
            }],
            created_at: NOW.into(),
        }
    }

    fn messages(&self, store: &ApplicationStore) -> Result<Vec<Message>, StorageError> {
        Ok(store
            .conversation(&self.scope.conversation_id)?
            .ok_or(StorageError::CorruptDatabase)?
            .messages)
    }
}

fn accepted(revision: u32, id: &str) -> SteeringOutcome {
    SteeringOutcome::Accepted {
        revision,
        message_id: MessageId(format!("user-{id}")),
    }
}

#[test]
fn lost_ack_and_closed_receipts_survive_restart_and_final() -> TestResult {
    let (fixture, mut store) = Fixture::begin()?;
    fixture.send(&mut store, "one", "  clarify exactly  ")?;
    assert_eq!(
        fixture.send(&mut store, "two", "second")?.outcome,
        accepted(2, "two")
    );
    drop(store);
    let mut store = fixture.reopen()?;
    assert_eq!(
        fixture
            .retry(&mut store, "one", "  clarify exactly  ")?
            .outcome,
        accepted(1, "one")
    );
    assert_eq!(
        fixture.retry(&mut store, "one", "clarify exactly")?.outcome,
        SteeringOutcome::Conflict
    );
    assert!(!store.bind_steering_pass(&fixture.scope, 1, "stale")?);
    assert!(store.bind_steering_pass(&fixture.scope, 2, "pass")?);
    assert!(store.finish_steering_task(&fixture.scope, 2, "pass", &fixture.answer())?);
    fixture.send(&mut store, "late", "late")?;
    drop(store);

    let mut store = fixture.reopen()?;
    let receipt = fixture.retry(&mut store, "one", "  clarify exactly  ")?;
    assert_eq!(receipt.outcome, accepted(1, "one"));
    assert_eq!(receipt.current_state, Some(SteeringTaskState::Final));
    assert_eq!(
        receipt.progress,
        Some(SteeringProgress {
            pass_id: Some("pass".into()),
            worked_on: true
        })
    );
    assert_eq!(
        fixture.retry(&mut store, "late", "late")?.outcome,
        SteeringOutcome::Closed(SteeringTaskState::Final)
    );
    assert_eq!(
        fixture.retry(&mut store, "late", "changed")?.outcome,
        SteeringOutcome::Conflict
    );
    let turns = store.steering_turns(&fixture.scope)?;
    assert_eq!(
        turns
            .iter()
            .map(|turn| turn.text.as_str())
            .collect::<Vec<_>>(),
        ["  clarify exactly  ", "second"]
    );
    assert_eq!(fixture.messages(&store)?.len(), 3);
    assert!(!store.finish_steering_task(&fixture.scope, 2, "pass", &fixture.answer())?);
    Ok(())
}

#[test]
fn stop_and_journal_limit_keep_the_original_disposition() -> TestResult {
    let (fixture, mut store) = Fixture::begin()?;
    fixture.send(&mut store, "one", "accepted")?;
    store.fail_next_steering_ack = true;
    assert!(store.stop_steering_task(&fixture.scope).is_err());
    assert_eq!(
        store
            .steering_task(&fixture.scope)?
            .ok_or("missing task")?
            .state,
        SteeringTaskState::Stopped
    );
    for number in 1..JOURNAL_LIMIT {
        assert_eq!(
            fixture
                .send(&mut store, &format!("late-{number}"), "late")?
                .outcome,
            SteeringOutcome::Closed(SteeringTaskState::Stopped)
        );
    }
    assert_eq!(
        fixture.send(&mut store, "overflow", "late")?.outcome,
        SteeringOutcome::Full
    );
    drop(store);
    let mut store = fixture.reopen()?;
    assert_eq!(
        fixture.retry(&mut store, "one", "accepted")?.outcome,
        accepted(1, "one")
    );
    assert_eq!(
        fixture.retry(&mut store, "late-1", "late")?.outcome,
        SteeringOutcome::Closed(SteeringTaskState::Stopped)
    );
    assert_eq!(
        fixture.retry(&mut store, "overflow", "late")?.outcome,
        SteeringOutcome::Full
    );
    assert_eq!(fixture.messages(&store)?.len(), 1);
    Ok(())
}

#[test]
fn intake_and_settlement_fail_before_commit_and_recover_after_commit() -> TestResult {
    let (fixture, mut store) = Fixture::begin()?;
    store.connection.execute_batch("CREATE TEMP TRIGGER fail_receipt BEFORE INSERT ON steering_receipts BEGIN SELECT RAISE(ABORT, 'intake fault'); END;")?;
    assert!(fixture.send(&mut store, "one", "clarifier").is_err());
    assert_eq!(
        store
            .steering_task(&fixture.scope)?
            .ok_or("missing task")?
            .revision,
        0
    );
    assert_eq!(
        store
            .steering_receipt(&fixture.scope, "one", "clarifier")?
            .outcome,
        SteeringOutcome::Unknown
    );
    store
        .connection
        .execute_batch("DROP TRIGGER fail_receipt")?;
    store.fail_next_steering_ack = true;
    assert!(fixture.send(&mut store, "one", "clarifier").is_err());
    drop(store);

    let mut store = fixture.reopen()?;
    assert_eq!(
        fixture.retry(&mut store, "one", "clarifier")?.outcome,
        accepted(1, "one")
    );
    store.connection.execute_batch("CREATE TEMP TRIGGER fail_settle BEFORE UPDATE OF pending_text ON steering_receipts BEGIN SELECT RAISE(ABORT, 'settlement fault'); END;")?;
    assert!(store.bind_steering_pass(&fixture.scope, 1, "pass").is_err());
    assert!(fixture.messages(&store)?.is_empty());
    assert_eq!(
        store.steering_turns(&fixture.scope)?[0].progress.pass_id,
        None
    );
    store.connection.execute_batch("DROP TRIGGER fail_settle")?;
    store.fail_next_steering_ack = true;
    assert!(store.bind_steering_pass(&fixture.scope, 1, "pass").is_err());
    drop(store);

    let mut store = fixture.reopen()?;
    assert_eq!(fixture.messages(&store)?.len(), 1);
    assert_eq!(
        store.steering_turns(&fixture.scope)?[0]
            .progress
            .pass_id
            .as_deref(),
        Some("pass")
    );
    assert!(!store.steering_turns(&fixture.scope)?[0].progress.worked_on);
    store.connection.execute_batch("CREATE TEMP TRIGGER fail_final BEFORE UPDATE OF state ON steering_tasks BEGIN SELECT RAISE(ABORT, 'terminal fault'); END;")?;
    assert!(
        store
            .finish_steering_task(&fixture.scope, 1, "pass", &fixture.answer())
            .is_err()
    );
    assert_eq!(fixture.messages(&store)?.len(), 1);
    assert!(!store.steering_turns(&fixture.scope)?[0].progress.worked_on);
    store.connection.execute_batch("DROP TRIGGER fail_final")?;
    store.fail_next_steering_ack = true;
    assert!(
        store
            .finish_steering_task(&fixture.scope, 1, "pass", &fixture.answer())
            .is_err()
    );
    drop(store);
    let store = fixture.reopen()?;
    assert_eq!(
        store
            .steering_task(&fixture.scope)?
            .ok_or("missing task")?
            .state,
        SteeringTaskState::Final
    );
    assert_eq!(fixture.messages(&store)?.len(), 2);
    Ok(())
}

#[test]
fn stop_failure_leaves_input_pending_and_recovery_materialises_only_once() -> TestResult {
    let (fixture, mut store) = Fixture::begin()?;
    fixture.send(&mut store, "one", "first")?;
    let mut observer = fixture.reopen()?;
    assert_eq!(
        observer
            .steering_task(&fixture.scope)?
            .ok_or("missing task")?
            .state,
        SteeringTaskState::Active
    );
    store.connection.execute_batch("CREATE TEMP TRIGGER fail_stop BEFORE UPDATE OF state ON steering_tasks BEGIN SELECT RAISE(ABORT, 'Stop fault'); END;")?;
    assert!(store.stop_steering_task(&fixture.scope).is_err());
    assert!(fixture.messages(&observer)?.is_empty());
    drop(store);
    assert_eq!(observer.recover_steering_after_restart()?, 1);
    drop(observer);
    let mut store = fixture.reopen()?;
    assert_eq!(store.recover_steering_after_restart()?, 0);
    assert_eq!(
        fixture.retry(&mut store, "one", "first")?.current_state,
        Some(SteeringTaskState::Interrupted)
    );
    assert_eq!(fixture.messages(&store)?.len(), 1);
    assert_eq!(
        store.steering_turns(&fixture.scope)?[0].progress.pass_id,
        None
    );
    Ok(())
}

#[test]
fn continuation_sees_late_broker_updates_and_deletion_fences_old_snapshots() -> TestResult {
    let (fixture, mut store) = Fixture::begin()?;
    let mut stale_writer = fixture.reopen()?;
    fixture.send(&mut store, "one", "clarifier")?;
    assert!(stale_writer.save_conversation(&fixture.snapshot).is_err());
    assert!(store.bind_steering_pass(&fixture.scope, 1, "pass")?);
    let unresolved = SteeringEffect {
        owner: "fixture".into(),
        attempt_id: "unresolved".into(),
        disposition: EffectDisposition::Unresolved,
    };
    let mut late = SteeringEffect {
        attempt_id: "late".into(),
        ..unresolved.clone()
    };
    let consumed = SteeringEffect {
        attempt_id: "consumed".into(),
        disposition: EffectDisposition::Consumed,
        ..unresolved.clone()
    };
    for effect in [&unresolved, &late, &consumed] {
        store.record_steering_effect(&fixture.scope, "pass", effect)?;
    }
    assert!(store.stop_steering_task(&fixture.scope)?);
    drop(store);
    let mut store = fixture.reopen()?;
    let next = store.continue_steering_task(&fixture.scope, RequestId("next".into()))?;
    assert_ne!(next.task_id, fixture.scope.task_id);
    assert_eq!(
        store.steering_task(&next)?.ok_or("missing task")?.revision,
        0
    );
    assert_eq!(store.steering_turns(&next)?.len(), 1);
    late.disposition = EffectDisposition::Verified;
    store.record_steering_effect(&fixture.scope, "pass", &late)?;
    assert!(stale_writer.save_conversation(&fixture.snapshot).is_err());
    assert_eq!(
        stale_writer.steering_effects(&next)?,
        [consumed, late.clone(), unresolved]
    );
    assert!(stale_writer.steering_turns(&next)?[0].progress.worked_on);
    assert!(store.bind_steering_pass(&next, 0, "pass")?);
    assert!(store.record_steering_effect(&next, "pass", &late).is_err());
    assert!(
        store
            .delete_conversation_and_reap_assets(&fixture.scope.conversation_id)?
            .0
    );
    assert_eq!(
        fixture
            .retry(&mut stale_writer, "one", "clarifier")?
            .outcome,
        SteeringOutcome::Unavailable
    );
    assert!(stale_writer.save_conversation(&fixture.snapshot).is_err());
    assert!(stale_writer.steering_effects(&next)?.is_empty());
    assert!(stale_writer.begin_steering_task(&fixture.scope).is_err());
    let remaining: i64 =
        store
            .connection
            .query_row("SELECT COUNT(*) FROM steering_receipts", [], |row| {
                row.get(0)
            })?;
    assert_eq!(remaining, 0);
    Ok(())
}

#[test]
fn concurrent_intake_serialises_against_stop_and_final() -> TestResult {
    for finish in [false, true] {
        let (fixture, mut store) = Fixture::begin()?;
        assert!(store.bind_steering_pass(&fixture.scope, 0, "pass")?);
        let barrier = Barrier::new(2);
        let (receipt, closed) = thread::scope(|threads| {
            let mut intake = fixture.reopen()?;
            let fixture = &fixture;
            let barrier = &barrier;
            let sender = threads.spawn(move || {
                barrier.wait();
                fixture.send(&mut intake, "race", "new")
            });
            barrier.wait();
            let closed = if finish {
                store.finish_steering_task(&fixture.scope, 0, "pass", &fixture.answer())
            } else {
                store.stop_steering_task(&fixture.scope)
            };
            Ok::<_, StorageError>((
                sender
                    .join()
                    .map_err(|_| StorageError::InvalidRecord("sender panicked"))??,
                closed?,
            ))
        })?;
        if receipt.outcome == accepted(1, "race") {
            assert_eq!(closed, !finish);
            assert_eq!(store.steering_turns(&fixture.scope)?.len(), 1);
            if finish {
                assert!(fixture.messages(&store)?.is_empty());
            } else {
                assert_eq!(fixture.messages(&store)?.len(), 1);
            }
        } else {
            assert!(closed);
            let terminal = if finish {
                SteeringTaskState::Final
            } else {
                SteeringTaskState::Stopped
            };
            assert_eq!(receipt.outcome, SteeringOutcome::Closed(terminal));
            assert!(store.steering_turns(&fixture.scope)?.is_empty());
        }
        assert_eq!(
            fixture.retry(&mut store, "race", "new")?.outcome,
            receipt.outcome
        );
    }
    Ok(())
}

#[test]
fn concurrent_late_receipt_and_delete_never_allow_a_stale_snapshot_to_win() -> TestResult {
    let (fixture, mut store) = Fixture::begin()?;
    fixture.send(&mut store, "one", "clarifier")?;
    assert!(store.bind_steering_pass(&fixture.scope, 1, "pass")?);
    let mut stale = fixture.reopen()?;
    let mut broker = fixture.reopen()?;
    let barrier = Barrier::new(3);
    let (stale_result, broker_result, deleted) = thread::scope(|threads| {
        let stale_writer = threads.spawn(|| {
            barrier.wait();
            stale.save_conversation(&fixture.snapshot)
        });
        let late_broker = threads.spawn(|| {
            barrier.wait();
            broker.record_steering_effect(
                &fixture.scope,
                "pass",
                &SteeringEffect {
                    owner: "fixture".into(),
                    attempt_id: "late".into(),
                    disposition: EffectDisposition::Verified,
                },
            )
        });
        barrier.wait();
        let deleted = store.delete_conversation_and_reap_assets(&fixture.scope.conversation_id);
        let stale_result = stale_writer.join().map_err(|_| "stale writer panicked")?;
        let broker_result = late_broker.join().map_err(|_| "fixture broker panicked")?;
        Ok::<_, Box<dyn Error>>((stale_result, broker_result, deleted?))
    })?;
    assert!(deleted.0);
    assert!(stale_result.is_err());
    assert!(
        broker_result.is_ok()
            || matches!(
                broker_result,
                Err(StorageError::InvalidRecord("steering task unavailable"))
            )
    );
    assert!(
        store
            .conversation(&fixture.scope.conversation_id)?
            .is_none()
    );
    assert!(store.steering_effects(&fixture.scope)?.is_empty());
    assert_eq!(
        fixture.retry(&mut store, "one", "clarifier")?.outcome,
        SteeringOutcome::Unavailable
    );
    Ok(())
}

mod owner_windows;

#[test]
fn preparation_preserves_text_without_admitting_a_superseded_pass() -> TestResult {
    let (fixture, mut store) = Fixture::begin()?;
    fixture.send(&mut store, "first", "First direction")?;
    let first = store
        .prepare_steering_prompt_history(&fixture.scope, 1)?
        .ok_or("prompt history missing")?;
    assert_eq!(first.messages.len(), 1);
    assert_eq!(
        store.steering_turns(&fixture.scope)?[0].progress.pass_id,
        None
    );

    fixture.send(&mut store, "second", "Clarify the first direction")?;
    assert!(!store.bind_steering_pass(&fixture.scope, 1, "old-pass")?);
    assert!(
        store
            .prepare_steering_prompt_history(&fixture.scope, 1)?
            .is_none()
    );
    let next = store
        .prepare_steering_prompt_history(&fixture.scope, 2)?
        .ok_or("revised prompt history missing")?;
    assert_eq!(
        next.messages
            .iter()
            .map(|message| &message.parts)
            .collect::<Vec<_>>(),
        [
            &vec![MessagePart::Text {
                text: "First direction".into()
            }],
            &vec![MessagePart::Text {
                text: "Clarify the first direction".into()
            }]
        ]
    );
    assert!(store.bind_steering_pass(&fixture.scope, 2, "new-pass")?);
    assert!(store.steering_pass_is_current(&fixture.scope, 2, "new-pass")?);
    assert!(!store.steering_pass_is_current(&fixture.scope, 1, "old-pass")?);
    store.stop_steering_task(&fixture.scope)?;
    assert!(!store.steering_pass_is_current(&fixture.scope, 2, "new-pass")?);
    Ok(())
}
