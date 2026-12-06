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
    run(dir, &["-c", "user.name=Hey Test", "-c", "user.email=test@example.test", "-c", "commit.gpgsign=false", "commit", "-m", contents]);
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
        run(&client, &["init", "--template=", "--initial-branch=main", &format!("--object-format={format}")]);
        let seeded = commit(&client, "seed");
        let projects = Projects::open(tmp.0.join("projects.toml"), tmp.0.join("projects")).unwrap();
        let name = projects.observe("laptop", &ProjectInfo {
            root: client.display().to_string(),
            remote: None,
            branch: Some("main".into()),
        }).unwrap();
        Self { _tmp: tmp, projects, client, name, seeded }
    }

    fn server(&self) -> Server<'_> {
        Server { projects: &self.projects, machine: "host" }
    }

    fn consent(&self, value: Consent) {
        self.projects.update(&self.name, |p| p.apply(Change::HostCopy(value))).unwrap();
    }

    fn begin(&self) -> Result<()> {
        self.projects.begin_native(&self.name, "laptop", &ProjectInfo {
            root: self.client.display().to_string(),
            remote: None,
            branch: Some("main".into()),
        })
    }

    fn approve(&self) {
        self.consent(Consent::Granted);
        self.begin().unwrap();
    }

    fn seed(&self) -> PathBuf {
        self.approve();
        let bytes = export(&self.client, BASE, None).unwrap().unwrap();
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
    assert!(f.begin().is_err());
    assert!(server.receive(&f.name, "laptop", &bundle).is_err());
    f.approve();
    assert!(server.tips(&f.name, "laptop").unwrap().base.is_none());
    assert!(server.receive(&f.name, "other-machine", &bundle).is_err());
    assert!(server.receive(&f.name, "laptop", &bundle[..bundle.len() / 2]).is_err());
    assert!(!target.exists());
    assert!(!f.projects.get(&f.name).unwrap().locations.contains_key("host"));
    fs::write(f.client.join("unsaved.txt"), "not committed").unwrap();
    server.receive(&f.name, "laptop", &bundle).unwrap();
    // Retry after a lost response must be safe.
    server.receive(&f.name, "laptop", &bundle).unwrap();
    assert!(!target.join("unsaved.txt").exists());
    assert_eq!(tip(&target, SOURCE).unwrap().as_deref(), Some(f.seeded.as_str()));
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
    let wrong = export(&f.client, "refs/heads/private", None).unwrap().unwrap();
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

    let inbound = export(&f.client, BASE, Some(&base)).unwrap().unwrap();
    assert!(server.receive(&f.name, "laptop", &inbound[..inbound.len() / 2]).is_err());
    assert_eq!(server.tips(&f.name, "laptop").unwrap().base.as_deref(), Some(base.as_str()));
    server.receive(&f.name, "laptop", &inbound).unwrap();
    let tips = server.tips(&f.name, "laptop").unwrap();
    assert_eq!(tips.base.as_deref(), Some(client_commit.as_str()));
    assert_eq!(tips.tasks.get("feature"), Some(&task_commit));
    let outbound = server.send(&f.name, "laptop", "feature", Some(&base)).unwrap().unwrap();
    assert_eq!(import(&f.client, TASK, TRACK, &outbound).unwrap(), task_commit);
    assert!(server.send(&f.name, "laptop", "feature", Some(&task_commit)).unwrap().is_none());
    assert!(server.send(&f.name, "laptop", "../main", None).is_err());
    assert_eq!(run(&f.client, &["rev-parse", "HEAD"]), client_commit);
    assert_eq!(run(&host, &["rev-parse", "HEAD"]), f.seeded);
    assert!(tip(&f.client, TASK).unwrap().is_none());
    assert_eq!(fs::read_to_string(f.client.join("same.txt")).unwrap(), "dirty client");
    assert_eq!(fs::read_to_string(host.join("same.txt")).unwrap(), "dirty host");
    let source = f.projects.get(&f.name).unwrap().native.unwrap();
    assert_eq!(overlap(&host, &source).unwrap(), ["hey/feature and the synced base both changed \"same.txt\""]);
    let (_, next_base) = server.start_task(&f.name, "laptop", "next").unwrap();
    assert_eq!(next_base, client_commit);
}

#[test]
fn rewritten_branches_do_not_replace_tracking_refs() {
    let f = Fixture::new();
    let host = f.seed();
    let server = f.server();
    let (task, _) = server.start_task(&f.name, "laptop", "feature").unwrap();
    let first_task = commit(&task, "task v1");
    let first_base = commit(&f.client, "base v1");
    let bytes = export(&f.client, BASE, Some(&f.seeded)).unwrap().unwrap();
    server.receive(&f.name, "laptop", &bytes).unwrap();
    let bytes = server.send(&f.name, "laptop", "feature", Some(&f.seeded)).unwrap().unwrap();
    import(&f.client, TASK, TRACK, &bytes).unwrap();

    run(&task, &["reset", "--hard", &f.seeded]);
    commit(&task, "rewritten task");
    run(&f.client, &["reset", "--hard", &f.seeded]);
    commit(&f.client, "rewritten base");
    let bytes = export(&f.client, BASE, Some(&first_base)).unwrap().unwrap();
    let error = server.receive(&f.name, "laptop", &bytes).unwrap_err();
    assert!(error.to_string().contains("diverged"));
    assert_eq!(tip(&host, SOURCE).unwrap().as_deref(), Some(first_base.as_str()));
    let bytes = server.send(&f.name, "laptop", "feature", Some(&first_task)).unwrap().unwrap();
    assert!(import(&f.client, TASK, TRACK, &bytes).unwrap_err().to_string().contains("diverged"));
    assert_eq!(tip(&f.client, TRACK).unwrap().as_deref(), Some(first_task.as_str()));
}
