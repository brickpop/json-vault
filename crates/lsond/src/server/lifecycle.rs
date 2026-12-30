use super::*;
use http_body_util::BodyExt;

fn fixture(script: &str) -> (tempfile::TempDir, State, GitRequest) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_owned();
    let git = root.join("git");
    fs::write(&git, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(&git, fs::Permissions::from_mode(0o700)).unwrap();
    let state = State {
        control: Default::default(),
        git,
        retry: Mutex::default(),
        serve_lock: control::FolderLock::acquire(fs::File::open(&root).unwrap()).unwrap(),
        root,
        locks: Mutex::default(),
        waiters: Mutex::default(),
        requests: Mutex::default(),
        connections: Arc::new(Semaphore::new(1)),
    };
    let request = GitRequest {
        name: "demo".into(),
        key_id: "test".into(),
        action: Action::Upload,
        query: String::new(),
        content_type: String::new(),
        protocol: String::new(),
    };
    (dir, state, request)
}
fn input() -> (File, u64) {
    (File::from_std(tempfile::tempfile().unwrap()), 0)
}

#[tokio::test]
async fn killed_receive_reclaims_quarantine() {
    let (_dir, state, mut request) = fixture(
        r#"
        /bin/mkdir -p "$GIT_PROJECT_ROOT/demo.git/objects/tmp_objdir-incoming-test"
        kill -KILL $$
    "#,
    );
    request.action = Action::Receive;
    let other = state.root.join("repos/other.git/objects/incoming-test");
    fs::create_dir_all(&other).unwrap();
    let gate = lock(&state, "demo");
    assert!(
        git_backend(&state, &request, input(), gate.clone().lock_owned().await)
            .await
            .is_err()
    );
    let _guard = timeout(Duration::from_secs(3), gate.lock()).await.unwrap();
    let objects = state.root.join("repos/demo.git/objects");
    assert!(objects.is_dir() && fs::read_dir(objects).unwrap().next().is_none());
    assert!(other.is_dir());
}

#[tokio::test]
async fn failed_input_is_not_a_complete_download() {
    let (_dir, state, request) = fixture("printf 'Content-Type: text/plain\\r\\n\\r\\nok'");
    let source = File::open(&state.root).await.unwrap();
    let reply = git_backend_stream(&state, &request, (source, 1), None, body_idle())
        .await
        .unwrap();
    assert!(reply.into_body().collect().await.is_err());
}

#[tokio::test]
async fn disconnect_stops_idle_backend() {
    let (_dir, state, request) = fixture(
        r#"
        echo $$ > "$LSOND_STATE/pid"
        printf 'Content-Type: text/plain\r\n\r\nok'
        exec /bin/sleep 10
    "#,
    );
    let response = git_backend_stream(&state, &request, input(), None, body_idle())
        .await
        .unwrap();
    let pid: i32 = fs::read_to_string(state.root.join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let mut body = response.into_body();
    body.frame().await.unwrap().unwrap();
    drop(body);
    for _ in 0..100 {
        if unsafe { libc::kill(pid, 0) } != 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("idle Git survived disconnect");
}

#[tokio::test]
async fn decoded_request_omits_encoding() {
    let (_dir, state, request) = fixture(
        r#"
        if test "${HTTP_CONTENT_ENCODING+set}" = set; then exit 1; fi
        printf 'Content-Type: text/plain\r\n\r\nok'
    "#,
    );
    let reply = git_backend_stream(&state, &request, input(), None, body_idle())
        .await
        .unwrap();
    assert_eq!(reply.into_body().collect().await.unwrap().to_bytes(), "ok");
}

#[tokio::test]
async fn maintenance_backoff_is_local_and_expires() {
    let (_dir, state, _) = fixture("exit 1");
    for name in ["demo", "other"] {
        let objects = state.root.join(format!("repos/{name}.git/objects"));
        fs::create_dir_all(objects.join("pack")).unwrap();
        fs::write(objects.join("pack/multi-pack-index"), []).unwrap();
    }
    let demo = lock(&state, "demo");
    assert!(
        maintain(&state, "demo", demo.clone().lock_owned().await)
            .await
            .is_err()
    );
    assert!(
        maintain(&state, "demo", demo.clone().lock_owned().await)
            .await
            .is_ok()
    );
    assert!(
        maintain(&state, "other", lock(&state, "other").lock_owned().await)
            .await
            .is_err()
    );
    state.retry.lock().unwrap().insert(
        "demo".into(),
        std::time::Instant::now() - Duration::from_secs(3601),
    );
    assert!(
        maintain(&state, "demo", demo.lock_owned().await)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn full_queue_cannot_hide_a_failed_download() {
    let (_dir, state, request) = fixture(
        r#"
        printf 'Content-Type: text/plain\r\n\r\n'
        /bin/dd if=/dev/zero bs=32768 count=32 2>/dev/null
        exit 1
    "#,
    );
    let idle = Duration::from_millis(100);
    let mut body = git_backend_stream(&state, &request, input(), None, idle)
        .await
        .unwrap()
        .into_body();
    tokio::time::sleep(idle * 5).await;
    for _ in 0..8 {
        assert!(
            !body
                .frame()
                .await
                .unwrap()
                .unwrap()
                .into_data()
                .unwrap()
                .is_empty()
        );
    }
    assert!(matches!(body.frame().await, Some(Err(_))));
    assert!(body.frame().await.is_none());
}

#[test]
fn unchanged_control_reuses_one_view() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("state");
    control::init(&root).unwrap();
    let cache = control::Cache::default();
    let view = cache.load(&root).unwrap();
    for _ in 0..100 {
        let current = cache.load(&root).unwrap();
        assert!(Arc::ptr_eq(&view, &current));
        assert!(
            control::key_id(&current, "demo", &"A".repeat(43))
                .unwrap()
                .is_none()
        );
    }
    let main = root.join("control.git/refs/heads/main");
    let other = dir.path().join("other");
    fs::rename(&main, &other).unwrap();
    std::os::unix::fs::symlink(&other, &main).unwrap();
    assert!(cache.load(&root).is_err());
}

#[tokio::test]
async fn alert_while_child_is_still_running() {
    let mut child = tokio::process::Command::new("/bin/sleep")
        .arg("30")
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let pid = child.id().unwrap();
    let mut alerts = 0;
    let wait = wait_for_group(&mut child, pid, "demo", Duration::from_millis(100), || {
        alerts += 1
    });
    assert!(timeout(Duration::from_secs(1), wait).await.is_err());
    assert_eq!(alerts, 1);
    assert!(child.try_wait().unwrap().is_none());
    child.kill().await.unwrap();
}

#[tokio::test]
async fn startup_releases_the_folder_before_exec() {
    let dir = tempfile::tempdir().unwrap();
    crate::init(dir.path()).unwrap();
    let git = test_git();
    let bind = || Server::bind(dir.path(), "127.0.0.1:0".parse().unwrap(), &git, None);
    let server = bind().await.unwrap();
    // Like a child between fork and exec, this shares the open file description.
    let inherited = server.state.serve_lock.file.try_clone().unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(header::VARY, "*".parse().unwrap());
    let result = server.run(headers, |_, _| async { unreachable!() }).await;
    assert!(result.unwrap_err().to_string().contains("reserved"));
    let next = bind().await.unwrap();
    drop(inherited);
    let inherited = next.state.serve_lock.file.try_clone().unwrap();
    drop(next);
    let unstarted = bind().await.unwrap();
    drop(inherited);
    let inherited = unstarted.state.serve_lock.file.try_clone().unwrap();
    drop(unstarted.run(HeaderMap::new(), |_, _| async { unreachable!() }));
    let root = dir.path().canonicalize().unwrap();
    let lock = control::FolderLock::acquire(control::owned_folder(&root).unwrap()).unwrap();
    drop(inherited);
    let inherited = lock.file.try_clone().unwrap();
    let error = Server::bind_locked(root, lock, "0.0.0.0:0".parse().unwrap(), &git, None)
        .await
        .err()
        .unwrap();
    assert!(error.to_string().contains("loopback"));
    bind().await.unwrap();
    drop(inherited);
}

fn test_git() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join("git"))
        .find(|path| path.is_file())
        .unwrap()
}

#[tokio::test]
async fn serving_leaves_the_folder_locked_for_git() {
    let dir = tempfile::tempdir().unwrap();
    crate::init(dir.path()).unwrap();
    let git = test_git();
    let bind = || Server::bind(dir.path(), "127.0.0.1:0".parse().unwrap(), &git, None);
    let server = bind().await.unwrap();
    let inherited = server.state.serve_lock.file.try_clone().unwrap();
    {
        let run = server.run(HeaderMap::new(), |_, _| async { unreachable!() });
        tokio::pin!(run);
        assert!(futures_util::poll!(run).is_pending());
    }
    let error = bind().await.err().unwrap();
    assert!(matches!(
        error.downcast_ref::<fs::TryLockError>(),
        Some(fs::TryLockError::WouldBlock)
    ));
    // Other children can still be between fork and exec. git_http.py checks
    // eventual reacquisition after the real Git process exits.
    drop(inherited);
}
