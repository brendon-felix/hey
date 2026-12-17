use super::*;
use crate::projects::Change;

const BASE: &str = "refs/heads/main";
const SOURCE: &str = "refs/remotes/hey-source/main";
const TASK: &str = "refs/heads/hey/feature";
const TRACK: &str = "refs/remotes/hey/feature";

struct Fixture {
    _tmp: Scratch,
    projects: Projects,
    client: PathBuf,
    name: String,
    seeded: String,
}

fn run(dir: &Path, args: &[&str]) -> String {
    git(dir, |c| c.args(args)).unwrap().trim().to_owned()
}

fn commit(dir: &Path, contents: &str) -> String {
    fs::write(dir.join("same.txt"), contents).unwrap();
    run(dir, &["add", "--", "same.txt"]);
    run(
        dir,
        &[
            "-c",
            "user.name=Hey Test",
            "-c",
            "user.email=test@example.test",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            contents,
        ],
    );
    run(dir, &["rev-parse", "HEAD"])
}

impl Fixture {
    fn new() -> Self {
        Self::with_format("sha1")
    }

    fn with_format(format: &str) -> Self {
        let tmp = Scratch::new(&std::env::temp_dir()).unwrap();
        let client = tmp.0.join("demo");
        fs::create_dir(&client).unwrap();
        run(
            &client,
            &[
                "init",
                "--template=",
                "--initial-branch=main",
                &format!("--object-format={format}"),
            ],
        );
        let seeded = commit(&client, "seed");
        let projects = Projects::open(tmp.0.join("projects.toml"), tmp.0.join("projects")).unwrap();
        let name = projects
            .observe(
                "laptop",
                &ProjectInfo {
                    root: client.display().to_string(),
                    remote: None,
                    branch: Some("main".into()),
                    head: Some(seeded.clone()),
                },
            )
            .unwrap();
        Self {
            _tmp: tmp,
            projects,
            client,
            name,
            seeded,
        }
    }

    fn server(&self) -> Server<'_> {
        Server {
            projects: &self.projects,
            machine: "host",
        }
    }

    fn consent(&self, value: Consent) {
        self.projects
            .update(&self.name, |p| p.apply(Change::HostCopy(value)))
            .unwrap();
    }

    fn begin(&self, confirmed: bool) -> Result<()> {
        self.projects.begin_native(
            &self.name,
            "laptop",
            &ProjectInfo {
                root: self.client.display().to_string(),
                remote: None,
                branch: Some("main".into()),
                head: Some(self.seeded.clone()),
            },
            None,
            confirmed,
        )
    }

    fn approve(&self) {
        self.begin(true).unwrap();
    }

    fn source(&self) -> Source {
        self.projects.get(&self.name).unwrap().native.unwrap()
    }

    fn seed(&self) -> PathBuf {
        self.approve();
        let bytes = export_source(&self.client, &self.source(), None)
            .unwrap()
            .unwrap();
        self.server().receive(&self.name, "laptop", &bytes).unwrap();
        self.projects.clone_dir(&self.name)
    }
}

#[test]
fn consent_seed_and_retry() {
    let f = Fixture::new();
    let server = f.server();
    let target = f.projects.clone_dir(&f.name);
    let bundle = export(&f.client, BASE, None).unwrap().unwrap();
    assert!(f.begin(false).is_err());
    f.consent(Consent::Granted);
    assert!(f.begin(false).is_err());
    assert!(server.receive(&f.name, "laptop", &bundle).is_err());
    f.approve();
    assert!(server.tips(&f.name, "laptop").unwrap().base.is_none());
    assert!(server.receive(&f.name, "other-machine", &bundle).is_err());
    assert!(
        server
            .receive(&f.name, "laptop", &bundle[..bundle.len() / 2])
            .is_err()
    );
    assert!(!target.exists());
    assert!(
        !f.projects
            .get(&f.name)
            .unwrap()
            .locations
            .contains_key("host")
    );
    fs::write(f.client.join("unsaved.txt"), "not committed").unwrap();
    server.receive(&f.name, "laptop", &bundle).unwrap();
    // Retry after a lost response must be safe.
    server.receive(&f.name, "laptop", &bundle).unwrap();
    assert!(!target.join("unsaved.txt").exists());
    assert_eq!(
        tip(&target, SOURCE).unwrap().as_deref(),
        Some(f.seeded.as_str())
    );
    assert_eq!(run(&target, &["rev-parse", "HEAD"]), f.seeded);
    assert!(tip(&target, BASE).unwrap().is_none());
    f.consent(Consent::Never);
    assert!(server.tips(&f.name, "laptop").is_err());
    assert!(server.receive(&f.name, "laptop", &bundle).is_err());
}

#[test]
fn seed_uses_the_clients_object_format() {
    let f = Fixture::with_format("sha256");
    let host = f.seed();
    assert_eq!(run(&host, &["rev-parse", "--show-object-format"]), "sha256");
    assert_eq!(run(&host, &["rev-parse", "HEAD"]), f.seeded);
}

#[test]
fn only_the_pinned_base_ref_can_seed_a_project() {
    let f = Fixture::new();
    f.approve();
    run(&f.client, &["branch", "private"]);
    let wrong = export(&f.client, "refs/heads/private", None)
        .unwrap()
        .unwrap();
    let result = f.server().receive(&f.name, "laptop", &wrong);
    assert!(result.unwrap_err().to_string().contains(BASE));
    assert!(!f.projects.clone_dir(&f.name).exists());
}

#[test]
fn incremental_exchange_preserves_worktrees_and_reports_overlap() {
    let f = Fixture::new();
    let host = f.seed();
    let server = f.server();
    let (task, base) = server.start_task(&f.name, "laptop", "feature").unwrap();
    assert_eq!(base, f.seeded);
    assert!(server.start_task(&f.name, "laptop", "feature").is_err());
    let task_commit = commit(&task, "host edit");
    let client_commit = commit(&f.client, "client edit");
    fs::write(host.join("same.txt"), "dirty host").unwrap();
    fs::write(f.client.join("same.txt"), "dirty client").unwrap();

    let inbound = export_source(&f.client, &f.source(), Some(&base))
        .unwrap()
        .unwrap();
    assert!(
        server
            .receive(&f.name, "laptop", &inbound[..inbound.len() / 2])
            .is_err()
    );
    assert_eq!(
        server.tips(&f.name, "laptop").unwrap().base.as_deref(),
        Some(base.as_str())
    );
    server.receive(&f.name, "laptop", &inbound).unwrap();
    let tips = server.tips(&f.name, "laptop").unwrap();
    assert_eq!(tips.base.as_deref(), Some(client_commit.as_str()));
    assert_eq!(tips.tasks.get("feature"), Some(&task_commit));
    let outbound = server
        .send(&f.name, "laptop", "feature", Some(&base))
        .unwrap()
        .unwrap();
    assert_eq!(
        import(&f.client, TASK, TRACK, &outbound, Some(&base)).unwrap(),
        task_commit
    );
    assert!(
        server
            .send(&f.name, "laptop", "feature", Some(&task_commit))
            .unwrap()
            .is_none()
    );
    assert!(server.send(&f.name, "laptop", "../main", None).is_err());
    assert_eq!(run(&f.client, &["rev-parse", "HEAD"]), client_commit);
    assert_eq!(run(&host, &["rev-parse", "HEAD"]), f.seeded);
    assert!(tip(&f.client, TASK).unwrap().is_none());
    assert_eq!(
        fs::read_to_string(f.client.join("same.txt")).unwrap(),
        "dirty client"
    );
    assert_eq!(
        fs::read_to_string(host.join("same.txt")).unwrap(),
        "dirty host"
    );
    let source = f.projects.get(&f.name).unwrap().native.unwrap();
    assert_eq!(
        overlap(&host, &source).unwrap(),
        ["hey/feature and the synced base both changed \"same.txt\""]
    );
    let (_, next_base) = server.start_task(&f.name, "laptop", "next").unwrap();
    assert_eq!(next_base, client_commit);
}

#[test]
fn first_task_repack_excludes_the_verified_local_base_without_a_tracking_ref() {
    let f = Fixture::new();
    f.seed();
    let server = f.server();
    let (task, _) = server.start_task(&f.name, "laptop", "feature").unwrap();
    let next = commit(&task, "small task");
    let outbound = server
        .send(&f.name, "laptop", "feature", Some(&f.seeded))
        .unwrap()
        .unwrap();
    let incoming = Incoming::verify(
        Some(&f.client),
        TASK,
        &outbound,
        None,
        None,
        false,
        Some(&f.seeded),
    )
    .unwrap();
    let bytes = fs::read(incoming.clean_bundle.as_ref().unwrap()).unwrap();
    let mut header = bytes
        .split(|byte| *byte == b'\n')
        .take_while(|line| !line.is_empty());
    let prerequisite = format!("-{} ", f.seeded);
    assert!(header.any(|line| line.starts_with(prerequisite.as_bytes())));
    assert!(tip(&f.client, TRACK).unwrap().is_none());
    incoming.publish(&f.client, TRACK, None).unwrap();
    assert_eq!(
        tip(&f.client, TRACK).unwrap().as_deref(),
        Some(next.as_str())
    );
}

#[test]
fn rewritten_branches_do_not_replace_tracking_refs() {
    let f = Fixture::new();
    let host = f.seed();
    let server = f.server();
    let (task, _) = server.start_task(&f.name, "laptop", "feature").unwrap();
    let first_task = commit(&task, "task v1");
    let first_base = commit(&f.client, "base v1");
    let bytes = export_source(&f.client, &f.source(), Some(&f.seeded))
        .unwrap()
        .unwrap();
    server.receive(&f.name, "laptop", &bytes).unwrap();
    let bytes = server
        .send(&f.name, "laptop", "feature", Some(&f.seeded))
        .unwrap()
        .unwrap();
    import(&f.client, TASK, TRACK, &bytes, Some(&f.seeded)).unwrap();

    run(&task, &["reset", "--hard", &f.seeded]);
    commit(&task, "rewritten task");
    run(&f.client, &["reset", "--hard", &f.seeded]);
    let rejected = commit(&f.client, "rewritten base");
    assert!(
        export_source(&f.client, &f.source(), Some(&first_base))
            .unwrap_err()
            .to_string()
            .contains("diverged")
    );
    // A client bypassing the export checks still cannot land the objects.
    let bytes = export(&f.client, BASE, None).unwrap().unwrap();
    let error = server.receive(&f.name, "laptop", &bytes).unwrap_err();
    assert!(error.to_string().contains("diverged"));
    assert!(!is_commit(&host, &rejected).unwrap());
    assert_eq!(
        tip(&host, SOURCE).unwrap().as_deref(),
        Some(first_base.as_str())
    );
    let bytes = server
        .send(&f.name, "laptop", "feature", Some(&first_task))
        .unwrap()
        .unwrap();
    assert!(
        import(&f.client, TASK, TRACK, &bytes, Some(&first_task))
            .unwrap_err()
            .to_string()
            .contains("diverged")
    );
    assert_eq!(
        tip(&f.client, TRACK).unwrap().as_deref(),
        Some(first_task.as_str())
    );
}

#[test]
fn seeds_the_approved_commit_even_when_the_branch_advances() {
    let f = Fixture::new();
    f.approve();
    let source = f.source();
    let newer = commit(&f.client, "not part of the seed");
    let wrong = export(&f.client, BASE, None).unwrap().unwrap();
    let server = f.server();
    let host = f.projects.clone_dir(&f.name);
    assert!(
        server
            .receive(&f.name, "laptop", &wrong)
            .unwrap_err()
            .to_string()
            .contains("approved seed")
    );
    assert!(!host.exists());

    let seed = export_source(&f.client, &source, None).unwrap().unwrap();
    server.receive(&f.name, "laptop", &seed).unwrap();
    assert!(!is_commit(&host, &newer).unwrap());
    assert_eq!(source_tip(&host, &source).unwrap(), f.seeded);
    assert!(
        export_source(&f.client, &source, Some(&"1".repeat(f.seeded.len())))
            .unwrap_err()
            .to_string()
            .contains("host base is unknown")
    );
}

#[test]
fn missing_host_tracking_ref_is_not_a_request_to_reseed() {
    let f = Fixture::new();
    let host = f.seed();
    run(&host, &["update-ref", "-d", SOURCE]);
    let server = f.server();
    assert!(server.tips(&f.name, "laptop").is_err());
    let bytes = export_source(&f.client, &f.source(), None)
        .unwrap()
        .unwrap();
    assert!(server.receive(&f.name, "laptop", &bytes).is_err());
    assert!(tip(&host, SOURCE).unwrap().is_none());
}

#[test]
fn source_requires_the_exact_live_root_and_no_remote() {
    let f = Fixture::new();
    f.approve();
    let source = f.source();
    run(
        &f.client,
        &["remote", "add", "origin", "https://example.test/repo"],
    );
    assert!(
        export_source(&f.client, &source, None)
            .unwrap_err()
            .to_string()
            .contains("Git remote")
    );
    run(&f.client, &["remote", "remove", "origin"]);
    let subdir = f.client.join("nested");
    fs::create_dir(&subdir).unwrap();
    assert!(
        export_source(&subdir, &source, None)
            .unwrap_err()
            .to_string()
            .contains("approved Git root")
    );
    fs::write(f.client.join(".git/shallow"), format!("{}\n", f.seeded)).unwrap();
    assert!(
        export_source(&f.client, &source, None)
            .unwrap_err()
            .to_string()
            .contains("shallow")
    );
}

#[test]
fn rejects_unrelated_history_even_when_it_was_merged_in_a_fast_forward() {
    let f = Fixture::new();
    let host = f.seed();
    run(&f.client, &["checkout", "--orphan", "unrelated"]);
    let unrelated = commit(&f.client, "different project");
    run(&f.client, &["checkout", "main"]);
    run(
        &f.client,
        &[
            "-c",
            "user.name=Hey Test",
            "-c",
            "user.email=test@example.test",
            "-c",
            "commit.gpgsign=false",
            "merge",
            "--allow-unrelated-histories",
            "-s",
            "ours",
            "-m",
            "merge unrelated",
            "unrelated",
        ],
    );
    let source = f.source();
    assert!(
        export_source(&f.client, &source, Some(&f.seeded))
            .unwrap_err()
            .to_string()
            .contains("unrelated history")
    );
    let unverified = export(&f.client, BASE, Some(&f.seeded)).unwrap().unwrap();
    assert!(
        f.server()
            .receive(&f.name, "laptop", &unverified)
            .unwrap_err()
            .to_string()
            .contains("unrelated history")
    );
    assert!(!is_commit(&host, &unrelated).unwrap());
    assert_eq!(source_tip(&host, &source).unwrap(), f.seeded);
}

#[test]
fn seed_discards_pack_objects_not_reachable_from_the_approved_ref() {
    use std::io::Write;
    use std::process::Stdio;

    let f = Fixture::new();
    f.approve();
    let extra = commit(&f.client, "private work not part of the seed");
    let mut pack = command(&f.client)
        .args(["pack-objects", "--revs", "--stdout"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(pack.stdin.take().unwrap(), "{extra}").unwrap();
    let pack = pack.wait_with_output().unwrap();
    assert!(pack.status.success());
    let mut bytes = format!("# v2 git bundle\n{} {BASE}\n\n", f.seeded).into_bytes();
    bytes.extend(pack.stdout);
    f.server().receive(&f.name, "laptop", &bytes).unwrap();
    let host = f.projects.clone_dir(&f.name);
    assert_eq!(source_tip(&host, &f.source()).unwrap(), f.seeded);
    assert!(!is_commit(&host, &extra).unwrap());
}

#[test]
fn native_registry_entries_cannot_be_merged() {
    let f = Fixture::new();
    f.approve();
    let other = f
        .projects
        .observe(
            "laptop",
            &ProjectInfo {
                root: f.client.join("other").display().to_string(),
                remote: None,
                branch: Some("main".into()),
                head: None,
            },
        )
        .unwrap();
    assert!(f.projects.merge(&f.name, &other).is_err());
    assert!(f.projects.merge(&other, &f.name).is_err());
    assert_eq!(f.source().seed, f.seeded);
    assert!(f.projects.get(&other).is_some());
}

#[cfg(unix)]
#[test]
fn published_checkout_and_task_parents_are_private() {
    use std::os::unix::fs::PermissionsExt;

    let f = Fixture::new();
    let host = f.seed();
    let (task, _) = f.server().start_task(&f.name, "laptop", "feature").unwrap();
    for dir in [
        &host,
        task.parent().unwrap(),
        task.parent().unwrap().parent().unwrap(),
    ] {
        assert_eq!(fs::metadata(dir).unwrap().permissions().mode() & 0o077, 0);
    }
}
