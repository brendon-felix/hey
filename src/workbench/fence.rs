/* -------------------------------------------------------------------------- */
/*                             workbench/fence.rs                             */
/* -------------------------------------------------------------------------- */

use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use rig_core::tool::ContentHash;
use rig_tools::process::{Launcher, Process, Spawn};
use rig_tools::workspace::{Contents, Excerpt, Listing, Local, Stat, Workspace};

/// This machine's files, but for those in `excluded` directories, which
/// every operation refuses and no listing shows. A command started
/// elsewhere may still reach them.
#[derive(Debug)]
pub struct Fenced {
    excluded: Vec<PathBuf>,
    admitted: Option<Vec<PathBuf>>,
}

impl Fenced {
    pub fn new(excluded: Vec<PathBuf>) -> Self {
        Self {
            excluded,
            admitted: None,
        }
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

impl Workspace for Fenced {
    fn stat(&self, path: &Path) -> io::Result<Stat> {
        self.check(path)?;
        Local.stat(path)
    }

    fn read(&self, path: &Path, limit: u64) -> io::Result<Contents> {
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
        // The built-in shell asks for `sh -c`; Windows has no `sh`.
        let (program, args) = crate::sh::invocation(program, args);
        Local.spawn(launcher, dir, &program, &args, how)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
