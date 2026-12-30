/* -------------------------------------------------------------------------- */
/*                             workbench/fence.rs                             */
/* -------------------------------------------------------------------------- */

use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use rig_core::tool::{ContentHash, content_hash};
use rig_tools::MAX_FILE_BYTES;
use rig_tools::process::{Launcher, Process, Spawn};
use rig_tools::workspace::{Contents, Excerpt, Listing, Local, Stat, Workspace};

/// This machine's files, but for those in `excluded` directories, which
/// every operation refuses and no listing shows. A command started
/// elsewhere may still reach them.
#[derive(Clone, Debug)]
pub struct Fenced {
    excluded: Vec<PathBuf>,
    admitted: Option<Vec<PathBuf>>,
    edit_version: Option<(PathBuf, ContentHash)>,
    shell: crate::sh::Shell,
}

impl Fenced {
    pub fn new(excluded: Vec<PathBuf>) -> Self {
        Self {
            excluded,
            admitted: None,
            edit_version: None,
            shell: crate::sh::Shell::default(),
        }
    }

    /// Runs the built-in tools' commands in `shell`.
    pub(crate) fn with_shell(mut self, shell: crate::sh::Shell) -> Self {
        self.shell = shell;
        self
    }

    pub(crate) fn guarded_edit(&self, path: PathBuf, expected: ContentHash) -> Self {
        let mut workspace = self.clone();
        workspace.edit_version = Some((path, expected));
        workspace
    }

    pub(crate) fn create_file(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        self.check_write_path(path)?;
        let parent = parent_of(path)?;
        std::fs::create_dir_all(parent)?;
        let mut builder = tempfile::Builder::new();
        builder.prefix(".hey-write-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o666));
        }
        let mut temporary = builder.tempfile_in(parent)?;
        temporary.write_all(bytes)?;
        temporary.as_file().sync_all()?;
        self.check_write_path(path)?;
        temporary
            .persist_noclobber(path)
            .map_err(|error| error.error)?;
        Ok(())
    }

    pub(crate) fn overwrite_file(
        &self,
        path: &Path,
        bytes: &[u8],
        expected: &ContentHash,
    ) -> io::Result<()> {
        self.check_write_path(path)?;
        let metadata = match std::fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_file() => metadata,
            Ok(_) => return Err(crate::file_tools::stale()),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Err(crate::file_tools::stale());
            }
            Err(error) => return Err(error),
        };
        if metadata.permissions().readonly() {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "the file is read-only",
            ));
        }
        let mut temporary = tempfile::Builder::new()
            .prefix(".hey-write-")
            .tempfile_in(parent_of(path)?)?;
        temporary.write_all(bytes)?;
        temporary
            .as_file()
            .set_permissions(metadata.permissions())?;
        temporary.as_file().sync_all()?;

        // Serialize the final check/publish among hey editors in this process.
        // Rechecking just before the atomic rename narrows, but cannot eliminate,
        // races with external processes that don't participate in this lock.
        static PUBLISH: Mutex<()> = Mutex::new(());
        let _guard = PUBLISH.lock().unwrap_or_else(PoisonError::into_inner);
        self.check_write_path(path)?;
        let now = match Local.read(path, MAX_FILE_BYTES) {
            Ok(now) => now,
            Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::InvalidInput) => {
                return Err(crate::file_tools::stale());
            }
            Err(error) => return Err(error),
        };
        if now.size > MAX_FILE_BYTES || content_hash(&now.bytes) != *expected {
            return Err(crate::file_tools::stale());
        }
        temporary.persist(path).map_err(|error| error.error)?;
        Ok(())
    }

    fn check_write_path(&self, path: &Path) -> io::Result<()> {
        self.check(path)?;
        if Local.canonical(path) != path {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "the resolved write path changed",
            ));
        }
        Ok(())
    }

    pub(super) fn with_admitted(mut self, admitted: Vec<PathBuf>) -> Self {
        self.admitted = Some(admitted);
        self
    }

    pub(crate) fn is_symlink(&self, path: &Path) -> io::Result<bool> {
        self.check(path)?;
        match std::fs::symlink_metadata(path) {
            Ok(metadata) => Ok(metadata.is_symlink()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn rename_new(&self, from: &Path, to: &Path) -> io::Result<()> {
        for path in [from, to] {
            self.check(path)?;
            if Local.canonical(path) != path || self.is_symlink(path)? {
                return Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    "path changed after batch validation",
                ));
            }
        }
        if !std::fs::symlink_metadata(from)?.is_file() {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "source is no longer a regular file",
            ));
        }
        crate::move_many::rename_new(from, to)
    }

    fn check(&self, path: &Path) -> io::Result<()> {
        if self.excluded.is_empty() && self.admitted.is_none() {
            return Ok(());
        }
        let canonical = Local.canonical(path);
        if self
            .admitted
            .as_ref()
            .is_some_and(|dirs| !dirs.iter().any(|dir| canonical.starts_with(dir)))
        {
            return Err(io::Error::new(
                ErrorKind::PermissionDenied,
                "path is outside this call's admitted directories",
            ));
        }
        match self.fence(&canonical) {
            Some(excluded) => Err(io::Error::new(
                ErrorKind::PermissionDenied,
                format!(
                    "{} is in {}, which the user's configuration keeps the host's agents out of",
                    path.display(),
                    excluded.display()
                ),
            )),
            None => Ok(()),
        }
    }

    /// The excluded directory a canonical `path` is in.
    fn fence(&self, path: &Path) -> Option<&Path> {
        self.excluded
            .iter()
            .find(|excluded| path.starts_with(excluded))
            .map(PathBuf::as_path)
    }
}

fn parent_of(path: &Path) -> io::Result<&Path> {
    path.parent()
        .ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, "the path has no parent directory"))
}

impl Workspace for Fenced {
    fn stat(&self, path: &Path) -> io::Result<Stat> {
        self.check(path)?;
        Local.stat(path)
    }

    fn read(&self, path: &Path, limit: u64) -> io::Result<Contents> {
        if self
            .edit_version
            .as_ref()
            .is_some_and(|(target, _)| target != path)
        {
            return Err(crate::file_tools::stale());
        }
        self.check(path)?;
        Local.read(path, limit)
    }

    fn read_files(&self, paths: &[PathBuf], limit: u64) -> Vec<Option<Vec<u8>>> {
        // Search reads in batches. With no exclusions, skip the per-file
        // canonicalization and singleton reads used to enforce them.
        if self.excluded.is_empty() {
            return Local.read_files(paths, limit);
        }
        paths
            .iter()
            .map(|path| {
                self.check(path).ok()?;
                Local
                    .read_files(std::slice::from_ref(path), limit)
                    .pop()
                    .flatten()
            })
            .collect()
    }

    fn excerpt(&self, path: &Path, first: usize, count: usize) -> io::Result<Excerpt> {
        self.check(path)?;
        Local.excerpt(path, first, count)
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        if let Some((target, hash)) = &self.edit_version {
            if target != path {
                return Err(crate::file_tools::stale());
            }
            return self.overwrite_file(path, bytes, hash);
        }
        self.check(path)?;
        Local.write(path, bytes)
    }

    fn replace(&self, path: &Path, bytes: &[u8], limit: u64) -> io::Result<io::Result<Contents>> {
        self.check(path)?;
        Local.replace(path, bytes, limit)
    }

    fn write_if(
        &self,
        path: &Path,
        bytes: &[u8],
        held: &ContentHash,
    ) -> io::Result<Option<Contents>> {
        if let Some((_, expected)) = &self.edit_version {
            // Return an error, not newer text the edit engine could rebase onto.
            if expected != held {
                return Err(crate::file_tools::stale());
            }
            self.write(path, bytes)?;
            return Ok(None);
        }
        self.check(path)?;
        Local.write_if(path, bytes, held)
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        self.check(path)?;
        Local.remove(path)
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.check(from)?;
        self.check(to)?;
        Local.rename(from, to)
    }

    fn canonical(&self, path: &Path) -> PathBuf {
        Local.canonical(path)
    }

    fn join(&self, base: &Path, path: &Path) -> PathBuf {
        Local.join(base, path)
    }

    fn files(&self, root: &Path, glob: Option<&str>, listing: Listing) -> io::Result<Vec<PathBuf>> {
        if self.excluded.is_empty() {
            return Local.files(root, glob, listing);
        }
        self.check(root)?;
        let canonical_root = Local.canonical(root);
        let files = Local.files(root, glob, listing)?;
        // Files come as `root` joined with their path below it, so their
        // place is known without resolving each one.
        let inside = |file: &PathBuf| match file.strip_prefix(root) {
            Ok(below) => self.fence(&canonical_root.join(below)).is_none(),
            Err(_) => self.check(file).is_ok(),
        };
        Ok(files.into_iter().filter(inside).collect())
    }

    fn spawn(
        &self,
        launcher: &Launcher,
        dir: Option<&Path>,
        program: &OsStr,
        args: &[OsString],
        how: Spawn,
    ) -> io::Result<Process> {
        if let Some(dir) = dir.or(launcher.cwd.as_deref()) {
            self.check(dir)?;
        }
        // The built-in tools ask for `sh -c`; Windows has no `sh`, and the
        // user may have chosen another shell.
        let (program, args) = self.shell.invocation(program, args);
        Local
            .spawn(launcher, dir, &program, &args, how)
            .map_err(|error| {
                let program = program.to_string_lossy();
                io::Error::new(error.kind(), format!("cannot start `{program}`: {error}"))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guarded_edit_checks_the_version_again_at_publication() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().canonicalize().unwrap().join("file");
        let expected = content_hash(b"original");
        let guarded = Fenced::new(Vec::new()).guarded_edit(path.clone(), expected.clone());
        std::fs::write(&path, "external").unwrap();
        assert!(guarded.write_if(&path, b"updated", &expected).is_err());
        assert!(guarded.write(&path, b"updated").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"external");
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
        std::fs::remove_file(&path).unwrap();
        assert!(guarded.write(&path, b"updated").is_err());
        assert!(!path.exists());
    }

    #[test]
    fn concurrent_creates_publish_only_one_file() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().canonicalize().unwrap().join("file");
        let workspace = Fenced::new(Vec::new());
        let start = std::sync::Barrier::new(2);
        let results = std::thread::scope(|scope| {
            let (start, workspace, path) = (&start, &workspace, &path);
            [b"first", b"other"]
                .map(|bytes| {
                    scope.spawn(move || {
                        start.wait();
                        workspace.create_file(path, bytes)
                    })
                })
                .map(|thread| thread.join().unwrap())
        });
        let lost = results.iter().position(Result::is_err).unwrap();
        assert_eq!(
            results[lost].as_ref().unwrap_err().kind(),
            ErrorKind::AlreadyExists
        );
        assert!(results[1 - lost].is_ok());
        assert_eq!(
            std::fs::read(&path).unwrap(),
            [b"first", b"other"][1 - lost]
        );
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[test]
    fn excluded_directories_are_refused_and_left_out_of_listings() {
        let root = std::env::temp_dir().join(format!("hey-fence-{}", std::process::id()));
        std::fs::create_dir_all(root.join("secret")).unwrap();
        std::fs::write(root.join("open.txt"), "open").unwrap();
        std::fs::write(root.join("secret/key.txt"), "key").unwrap();
        let canonical = root.canonicalize().unwrap();
        let fenced = Fenced::new(vec![canonical.join("secret")]);

        assert!(fenced.read(&root.join("open.txt"), 100).is_ok());
        let refused = fenced
            .read(&root.join("secret/../secret/key.txt"), 100)
            .unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::PermissionDenied);
        assert!(fenced.write(&root.join("secret/new.txt"), b"x").is_err());
        assert!(!root.join("secret/new.txt").exists());

        let listed = fenced.files(&root, None, Listing::Visible).unwrap();
        assert_eq!(listed, [root.join("open.txt")]);

        let paths = [root.join("open.txt"), root.join("secret/key.txt")];
        assert_eq!(
            fenced.read_files(&paths, 100),
            [Some(b"open".to_vec()), None]
        );
        let unfenced = Fenced::new(Vec::new());
        assert_eq!(
            unfenced.read_files(&paths, 100),
            Local.read_files(&paths, 100)
        );
        assert_eq!(
            unfenced.files(&root, None, Listing::Visible).unwrap(),
            Local.files(&root, None, Listing::Visible).unwrap(),
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
