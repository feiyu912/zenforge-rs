use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use tokio::sync::Notify;
use zf_jobs::{JobError, JobId, JobManager, JobRecord, JobStatus};

#[tokio::test]
async fn completed_job_records_output_and_timestamps() {
    let manager = JobManager::new();
    let id = manager.submit("greet", async { Ok("hello".to_string()) });
    assert!(
        manager.status(&id).is_some(),
        "job is visible as soon as submit returns"
    );

    let record = manager.wait(&id).await.expect("job completes");
    assert_eq!(record.id, id);
    assert_eq!(record.name, "greet");
    assert_eq!(record.status, JobStatus::Completed);
    assert_eq!(record.output.as_deref(), Some("hello"));
    assert_eq!(record.error, None);
    let started = record.started_at.expect("started_at is recorded");
    let finished = record.finished_at.expect("finished_at is recorded");
    assert!(started >= record.created_at);
    assert!(finished >= started);
}

#[tokio::test]
async fn failed_job_records_error() {
    let manager = JobManager::new();
    let id = manager.submit("explode", async { Err("boom".to_string()) });

    let record = manager
        .wait(&id)
        .await
        .expect("wait succeeds even for a failed job");
    assert_eq!(record.status, JobStatus::Failed);
    assert_eq!(record.error.as_deref(), Some("boom"));
    assert_eq!(record.output, None);
    assert!(record.finished_at.is_some());
}

#[tokio::test]
async fn concurrent_jobs_each_complete_with_their_own_output() {
    let manager = JobManager::new();
    let mut ids = Vec::new();
    for n in 0..3u32 {
        let delay = Duration::from_millis(10 * u64::from(3 - n));
        ids.push(manager.submit("worker", async move {
            tokio::time::sleep(delay).await;
            Ok(format!("done-{n}"))
        }));
    }

    for (n, id) in ids.iter().enumerate() {
        let record = manager.wait(id).await.expect("job completes");
        assert_eq!(record.status, JobStatus::Completed);
        assert_eq!(record.output, Some(format!("done-{n}")));
        assert_eq!(record.error, None);
    }
    assert_eq!(manager.list().len(), 3);
}

#[tokio::test]
async fn wait_rejects_unknown_id() {
    let manager = JobManager::new();
    let unknown = JobId::new();
    assert!(manager.status(&unknown).is_none());

    match manager.wait(&unknown).await {
        Err(JobError::NotFound { id }) => assert_eq!(id, unknown.as_str()),
        other => panic!("expected NotFound, got {other:?}"),
    }
}

#[tokio::test]
async fn list_orders_jobs_by_creation_time() {
    let manager = JobManager::new();
    let mut submitted = Vec::new();
    for n in 0..3 {
        submitted.push(manager.submit("numbered", async move { Ok(n.to_string()) }));
    }
    for id in &submitted {
        manager.wait(id).await.expect("job completes");
    }

    let listed = manager.list();
    let listed_ids: Vec<JobId> = listed.iter().map(|record| record.id.clone()).collect();
    assert_eq!(listed_ids, submitted);
    for pair in listed.windows(2) {
        assert!(pair[0].created_at <= pair[1].created_at);
    }
}

#[tokio::test]
async fn running_state_is_observable_before_completion() {
    let manager = JobManager::new();
    let gate = Arc::new(Notify::new());
    let job_gate = Arc::clone(&gate);
    let id = manager.submit("gated", async move {
        job_gate.notified().await;
        Ok("released".to_string())
    });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let status = manager.status(&id).expect("job is known").status;
        if status == JobStatus::Running {
            break;
        }
        assert!(
            !status.is_terminal(),
            "job finished before it could be observed running"
        );
        assert!(tokio::time::Instant::now() < deadline, "job never started");
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let in_flight = manager.status(&id).expect("job is known");
    assert_eq!(in_flight.output, None);
    assert_eq!(in_flight.finished_at, None);

    gate.notify_one();
    let record = manager.wait(&id).await.expect("job completes");
    assert_eq!(record.status, JobStatus::Completed);
    assert_eq!(record.output.as_deref(), Some("released"));
}

#[test]
fn job_status_serializes_snake_case() {
    let cases = [
        (JobStatus::Pending, "\"pending\""),
        (JobStatus::Running, "\"running\""),
        (JobStatus::Completed, "\"completed\""),
        (JobStatus::Failed, "\"failed\""),
    ];
    for (status, json) in cases {
        assert_eq!(serde_json::to_string(&status).expect("serializes"), json);
        assert_eq!(
            serde_json::from_str::<JobStatus>(json).expect("deserializes"),
            status
        );
    }
}

#[test]
fn job_record_round_trips_through_json() {
    let now = Utc::now();
    let record = JobRecord {
        id: JobId::new(),
        name: "roundtrip".to_string(),
        status: JobStatus::Completed,
        created_at: now,
        started_at: Some(now),
        finished_at: Some(now),
        output: Some("ok".to_string()),
        error: None,
    };

    let json = serde_json::to_string(&record).expect("serializes");
    assert!(json.contains("\"status\":\"completed\""));
    let back: JobRecord = serde_json::from_str(&json).expect("deserializes");
    assert_eq!(back, record);
}
