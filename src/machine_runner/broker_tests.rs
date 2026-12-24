use super::*;

#[tokio::test]
async fn broker_requires_pairing_and_matches_reports_to_pending_jobs() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("token");
    let token = "ab".repeat(32);
    std::fs::write(&file, &token).unwrap();
    let broker = Arc::new(BTreeMap::from([(
        "desk".into(),
        Runner {
            allow_exec: true,
            token_file: file.clone(),
            token_digest: Sha256::digest(&token).into(),
            turn: tokio::sync::Mutex::default(),
            slot: Mutex::default(),
            ready: tokio::sync::Notify::new(),
        },
    )]));
    let runner = &broker["desk"];
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!(
        "http://{}/v1/machine-runner",
        listener.local_addr().unwrap()
    );
    let app = endpoints(broker.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let http = reqwest::Client::new();
    let next = format!("{base}/desk/next");
    let report = format!("{base}/desk/report");
    assert!(
        dispatch(runner, "README.md")
            .await
            .unwrap_err()
            .to_string()
            .contains("not available")
    );
    assert_eq!(
        http.get(&next)
            .bearer_auth("cd".repeat(32))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let poll = tokio::spawn({
        let req = http.get(&next).bearer_auth(&token);
        async move { req.send().await.unwrap() }
    });
    timeout(Duration::from_secs(2), async {
        while runner.slot.lock().unwrap().waiting.is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        dispatch_exec(runner, "printf hello", 3)
            .await
            .unwrap_err()
            .to_string()
            .contains("not enabled by this runner")
    );
    let worker = tokio::spawn({
        let broker = broker.clone();
        async move { dispatch(&broker["desk"], "README.md").await }
    });
    let response = poll.await.unwrap();
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    // A read job can still be decoded by a strict pre-exec runner.
    let wire: serde_json::Value = response.json().await.unwrap();
    assert_eq!(wire.as_object().unwrap().len(), 2);
    let job: Job = serde_json::from_value(wire).unwrap();
    assert_eq!(job.path, "README.md");
    let submit = |id: &str| {
        http.post(&report).bearer_auth(&token).json(&Report {
            id: id.into(),
            result: Ok("text".into()),
        })
    };
    assert_eq!(
        submit("unrelated").send().await.unwrap().status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        submit(&job.id).send().await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(worker.await.unwrap().unwrap(), "text");
    assert_eq!(
        submit(&job.id).send().await.unwrap().status(),
        StatusCode::CONFLICT
    );
    let poll = tokio::spawn({
        let req = http.get(&next).bearer_auth(&token).header(EXEC_HEADER, "1");
        async move { req.send().await.unwrap() }
    });
    let worker = tokio::spawn({
        let broker = broker.clone();
        async move { dispatch_exec(&broker["desk"], "printf hello", 3).await }
    });
    let job: Job = poll.await.unwrap().json().await.unwrap();
    assert_eq!(job.command.as_deref(), Some("printf hello"));
    assert_eq!(job.timeout_secs, Some(3));
    assert!(job.path.is_empty());
    assert_eq!(
        submit(&job.id).send().await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(worker.await.unwrap().unwrap(), "text");
    std::fs::remove_file(file).unwrap();
    assert_eq!(
        http.get(&next)
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    server.abort();
}

#[tokio::test]
async fn cancelling_a_read_releases_the_slot_without_replaying() {
    let runner = Runner {
        allow_exec: false,
        token_file: PathBuf::new(),
        token_digest: [0; 32],
        turn: tokio::sync::Mutex::default(),
        slot: Mutex::default(),
        ready: tokio::sync::Notify::new(),
    };
    let (poll, job) = oneshot::channel();
    runner.slot.lock().unwrap().waiting = Some(Poll {
        tx: poll,
        allow_exec: true,
    });
    assert!(
        dispatch_exec(&runner, "printf hello", 3)
            .await
            .unwrap_err()
            .to_string()
            .contains("disabled in the host registry")
    );
    let mut read = Box::pin(dispatch(&runner, "README.md"));
    tokio::select! { biased; _ = &mut read => panic!("expected a pending read"), _ = job => {} }
    drop(read);
    let slot = runner.slot.lock().unwrap();
    assert!(slot.active.is_none());
    assert!(slot.waiting.is_none());
}

#[tokio::test]
async fn a_second_job_waits_for_the_first() {
    let runner = Runner {
        allow_exec: false,
        token_file: PathBuf::new(),
        token_digest: [0; 32],
        turn: tokio::sync::Mutex::default(),
        slot: Mutex::default(),
        ready: tokio::sync::Notify::new(),
    };
    let worker = async {
        for _ in 0..2 {
            let (tx, job) = oneshot::channel();
            runner.slot.lock().unwrap().waiting = Some(Poll {
                tx,
                allow_exec: false,
            });
            runner.ready.notify_one();
            let job = job.await.unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
            let (id, tx) = runner.slot.lock().unwrap().active.take().unwrap();
            assert_eq!(id, job.id);
            tx.send(Ok(job.path)).unwrap();
        }
    };
    let (first, second, ()) = tokio::join!(dispatch(&runner, "a"), dispatch(&runner, "b"), worker);
    assert_eq!(first.unwrap(), "a");
    assert_eq!(second.unwrap(), "b");
}
