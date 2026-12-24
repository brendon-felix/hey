/* -------------------------------------------------------------------------- */
/*                               skills/tool.rs                               */
/* -------------------------------------------------------------------------- */

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use rig_core::completion::ToolAnnotations;
use rig_core::tool::{Tool, ToolContext, ToolErrorKind, ToolExecutionError, args_schema};
use rig_tools::workspace::{Local, Workspace};
use schemars::JsonSchema;
use serde::Deserialize;

use super::{CATALOG_ENTRIES, Invocation, Skill, TOOL};

/// Lists or loads the skills the model may invoke.
#[derive(Default)]
pub struct Load {
    pub skills: Arc<[Skill]>,
    excluded: Vec<PathBuf>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LoadArgs {
    /// A skill name to load. Omit it for the full catalog, one page at a time.
    pub name: Option<String>,
    /// Next offset returned by the catalog. Only when listing without a name.
    pub offset: Option<usize>,
    /// The SKILL.md digest from an earlier activation, to pin a reload: `sha256:` and at least
    /// its first 12 digits.
    pub version: Option<String>,
    /// The directory from an earlier activation, to pin the skill's source.
    pub directory: Option<PathBuf>,
    /// The machine recorded in the skill activation, to reject the wrong route.
    pub owner: Option<String>,
    /// Resolve a relative bundled path on this machine, without reading it.
    /// Requires name, version, directory and owner from the loaded skill.
    pub resource: Option<PathBuf>,
}

impl Load {
    pub(super) fn new(skills: Arc<[Skill]>) -> Self {
        Self {
            skills,
            ..Self::default()
        }
    }

    pub(crate) fn excluding(mut self, excluded: Vec<PathBuf>) -> Self {
        self.excluded = excluded;
        self
    }

    fn allowed(&self, path: &Path) -> bool {
        if self.excluded.is_empty() {
            return true;
        }
        let canonical = Local.canonical(path);
        !self
            .excluded
            .iter()
            .any(|dir| path.starts_with(dir) || canonical.starts_with(dir))
    }

    fn resource(&self, directory: &Path, relative: &Path) -> Result<PathBuf, ToolExecutionError> {
        if !relative
            .components()
            .any(|part| matches!(part, Component::Normal(_)))
            || relative
                .components()
                .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
        {
            return Err(ToolExecutionError::invalid_args(
                "`resource` must be a relative path inside the skill directory, without `..`",
            ));
        }
        let path = directory.join(relative);
        let missing = || {
            ToolExecutionError::new(
                ToolErrorKind::NotFound,
                "no such bundled resource inside the skill directory",
            )
        };
        if !self.allowed(&path) {
            return Err(missing());
        }
        let root = directory.canonicalize().map_err(|_| missing())?;
        let path = path.canonicalize().map_err(|_| missing())?;
        if !path.starts_with(&root) || !self.allowed(&path) {
            return Err(missing());
        }
        Ok(path)
    }

    fn load(&self, mut args: LoadArgs, machine: &str) -> Result<String, ToolExecutionError> {
        // Some strict adapters send neutral values for unused optional fields.
        // A nonempty resource still requires the complete pinned identity.
        args.name = args.name.filter(|name| !name.trim().is_empty());
        args.offset = args.offset.filter(|offset| *offset != 0);
        args.version = args.version.filter(|value| !value.trim().is_empty());
        args.directory = args.directory.filter(|path| !path.as_os_str().is_empty());
        args.owner = args.owner.filter(|value| !value.trim().is_empty());
        args.resource = args.resource.filter(|path| !path.as_os_str().is_empty());
        let available = || {
            self.skills
                .iter()
                .filter(|skill| skill.invocation == Invocation::Auto)
        };
        let Some(name) = args.name else {
            if args.resource.is_some()
                || args.version.is_some()
                || args.directory.is_some()
                || args.owner.is_some()
            {
                return Err(ToolExecutionError::invalid_args(
                    "`resource`, `version`, `directory` and `owner` require a skill name",
                ));
            }
            let offset = args.offset.unwrap_or_default();
            let count = available().count();
            if count == 0 {
                return Ok("No model-invocable skills on this machine.".into());
            }
            if offset >= count {
                return Err(ToolExecutionError::invalid_args(
                    "catalog offset is out of range; omit it to start at the beginning",
                ));
            }
            let entries = super::page(available().skip(offset), CATALOG_ENTRIES);
            let next = offset + entries.len();
            let mut catalog = super::catalog(entries);
            if next < count {
                catalog.push_str(&format!("\nShown through {next} of {count}. For the next page, call `skill` without a name, with `offset: {next}` on the same machine."));
            }
            return Ok(catalog);
        };
        if args.offset.is_some() {
            return Err(ToolExecutionError::invalid_args(
                "`offset` is only for listing skills",
            ));
        }
        if args.resource.is_some()
            && (args.version.is_none() || args.directory.is_none() || args.owner.is_none())
        {
            return Err(ToolExecutionError::invalid_args(
                "resolving a resource requires the `version`, `directory` and `owner` of the loaded skill",
            ));
        }
        if let Some(owner) = args.owner.as_deref().filter(|owner| *owner != machine) {
            return Err(ToolExecutionError::invalid_args(format!(
                "`{name}` was loaded on `{owner}`, but this call ran on `{machine}`; target `{owner}`"
            )));
        }
        let missing = || {
            // Never names a skill the model may not load, nor the one refused.
            let names = available()
                .filter(|skill| skill.name.as_str() != name)
                .filter(|skill| self.allowed(&skill.dir) && self.allowed(&skill.file()))
                .map(|skill| {
                    (
                        format!("`{}`", skill.name.as_str()),
                        skill.name.as_str().into(),
                    )
                });
            let near = crate::closest::closest(&name, names, SUGGESTED);
            let hint = if near.is_empty() {
                "nothing here has a similar name, so do not guess another".to_owned()
            } else {
                format!("the closest are {}", near.join(", "))
            };
            ToolExecutionError::new(
                ToolErrorKind::NotFound,
                format!(
                    "no available skill `{name}` on `{machine}`; {hint}. `name` is a skill's exact \
                     name and nothing else; call `skill` without a name to list skills"
                ),
            )
        };
        let skill = available()
            .find(|skill| skill.name.as_str() == name)
            .ok_or_else(missing)?;
        if !self.allowed(&skill.dir) || !self.allowed(&skill.file()) {
            return Err(missing());
        }
        let (activation, text) = skill
            .open(machine)
            .map_err(|error| ToolExecutionError::new(ToolErrorKind::Other, format!("{error:#}")))?;
        if activation.invocation != Invocation::Auto {
            return Err(missing());
        }
        if args
            .version
            .as_deref()
            .is_some_and(|version| !same_version(version, &activation.version))
            || args
                .directory
                .is_some_and(|dir| dir != activation.directory)
        {
            return Err(ToolExecutionError::invalid_args(format!(
                "the recorded source or version of `{name}` is not available on `{machine}`, which has version `{}` in `{}`. If you miscopied the recorded one, retry with it copied exactly (its first 12 digits are enough); otherwise do not silently substitute this copy",
                activation
                    .version
                    .get(..VERSION_PREFIX)
                    .unwrap_or(&activation.version),
                activation.directory.display()
            )));
        }
        if let Some(resource) = args.resource {
            // Return a path, not its contents. The normal file tool still
            // checks permissions and directory grants when opening it.
            let path = self.resource(&activation.directory, &resource)?;
            return Ok(format!(
                "Bundled resource on `{machine}`: {}\nUse this absolute path on `{machine}` with the appropriate file tool.",
                path.display()
            ));
        }
        Ok(activation.content(&text))
    }
}

/// The most names suggested for an unknown one.
const SUGGESTED: usize = 3;

/// Shortest digest that pins a version: `sha256:` and 12 digits.
const VERSION_PREFIX: usize = "sha256:".len() + 12;

/// Whether `recorded` is `current` or enough of its start. Models miscopy
/// whole digests.
fn same_version(recorded: &str, current: &str) -> bool {
    recorded == current || recorded.len() >= VERSION_PREFIX && current.starts_with(recorded)
}

impl Tool for Load {
    const NAME: &'static str = TOOL;
    type Args = LoadArgs;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Lists the full skill catalog (omit the name and follow any next-page offset), loads a \
         named skill, or resolves a path relative to a loaded skill on this machine. When the \
         task matches a skill's description, load it before starting and follow its instructions."
            .into()
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<LoadArgs>()
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default()
            .with_read_only(true)
            .with_open_world(false)
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: LoadArgs,
    ) -> Result<String, ToolExecutionError> {
        self.load(args, &crate::toolbox::machine_name())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::skills::{Found, Source};

    fn call(loader: &Load, args: Value, machine: &str) -> Result<String, ToolExecutionError> {
        loader.load(serde_json::from_value(args).unwrap(), machine)
    }

    #[test]
    fn shortlist_is_relevant_but_the_full_catalog_and_named_load_are_unfiltered() {
        let temp = tempfile::tempdir().unwrap();
        let mut found = Found::default();
        for index in 0..55 {
            let name = format!("fixture-{index:02}");
            let dir = temp.path().join(&name);
            let description = if matches!(index, 52 | 54) {
                "Review quaternion math"
            } else {
                "Sort colored tiles"
            };
            let text = format!("---\nname: {name}\ndescription: {description}\n---\nDo the work.");
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(dir.join("SKILL.md"), &text).unwrap();
            found
                .skills
                .push(Skill::describe(&text, dir, Source::Project).unwrap());
        }
        found.skills[54].invocation = Invocation::Manual;

        let prompt = "Please review the quaternion calculations";
        let shortlist = found.catalog(prompt).unwrap();
        assert!(
            shortlist.contains("full catalog") && shortlist.contains("<name>fixture-52</name>")
        );
        assert_eq!(shortlist.matches("<name>").count(), 1);
        let client = crate::skills::client_catalog("desk", &found.skills, prompt, true).unwrap();
        assert!(client.contains("fixture-52") && !client.contains("fixture-00"));
        let fallback = crate::skills::client_catalog("desk", &found.skills, prompt, false).unwrap();
        assert!(fallback.contains("fixture-52") && fallback.contains("fixture-00"));

        let loader = found.loader();
        let first = call(&loader, json!({}), "desk").unwrap();
        assert!(first.contains("offset: 24"), "{first}");
        let second = call(&loader, json!({"offset": 24}), "desk").unwrap();
        assert!(second.contains("offset: 48"), "{second}");
        let last = call(&loader, json!({"offset": 48}), "desk").unwrap();
        assert!(!last.contains("next page"), "{last}");
        let all = format!("{first}{second}{last}");
        for index in 0..54 {
            assert_eq!(
                all.matches(&format!("<name>fixture-{index:02}</name>"))
                    .count(),
                1
            );
        }
        assert!(!all.contains("<name>fixture-54</name>"));
        assert!(
            call(&loader, json!({"name":"fixture-53"}), "desk")
                .unwrap()
                .contains("Do the work.")
        );
        let error = |args| call(&loader, args, "desk").unwrap_err().to_string();
        let manual = error(json!({"name":"fixture-54"}));
        assert!(manual.contains("no available skill `fixture-54`"));
        assert_eq!(manual.matches("fixture-54").count(), 1, "{manual}");
        let extra = error(json!({"name":"fixture-53 Nash"}));
        assert!(extra.contains("closest are `fixture-53`"), "{extra}");
        assert!(!extra.contains("`fixture-54`"), "{extra}");
        assert!(error(json!({"name":"merge"})).contains("nothing here has a similar name"));
        let fenced = found
            .loader()
            .excluding(vec![temp.path().join("fixture-53")]);
        let hidden = call(&fenced, json!({"name":"fixture-53 Nash"}), "desk")
            .unwrap_err()
            .to_string();
        assert!(!hidden.contains("`fixture-53`"), "{hidden}");
        let strict = json!({"name":"fixture-53", "offset":0, "version":"",
            "directory":"", "owner":"", "resource":""});
        assert!(
            call(&loader, strict, "desk")
                .unwrap()
                .contains("Do the work.")
        );
    }

    #[test]
    fn bundled_paths_require_the_original_owner_source_and_version() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("bundle");
        let docs = dir.join("references");
        std::fs::create_dir_all(&docs).unwrap();
        let resource = docs.join("guide.md");
        std::fs::write(&resource, "not returned by the resolver").unwrap();
        let file = dir.join("SKILL.md");
        let text = "---\nname: bundle\ndescription: Fixture bundle\n---\nRead references/guide.md.";
        std::fs::write(&file, text).unwrap();
        let skill = Skill::load(dir.clone(), Source::Project).unwrap();
        let (activation, _) = skill.open("desk").unwrap();
        let loader = Load::new(Arc::from([skill]));
        let mut args = json!({"name": "bundle", "owner": "desk", "directory": dir, "version": activation.version, "resource": "references/guide.md"});
        let result = call(&loader, args.clone(), "desk").unwrap();
        assert!(result.contains("on `desk`"));
        assert!(result.contains(&resource.canonicalize().unwrap().display().to_string()));
        assert!(!result.contains("not returned by the resolver"));
        assert!(
            call(&loader, args.clone(), "host")
                .unwrap_err()
                .to_string()
                .contains("target `desk`")
        );
        let version = args["version"].as_str().unwrap().to_owned();
        for (length, accepted) in [
            (VERSION_PREFIX, true),
            (VERSION_PREFIX - 1, false),
            (7, false),
        ] {
            let mut short = args.clone();
            short["version"] = json!(version[..length]);
            assert_eq!(call(&loader, short, "desk").is_ok(), accepted, "{length}");
        }
        let mut miscopied = args.clone();
        miscopied["version"] = json!(format!("{}0", &version[..version.len() - 2]));
        assert!(
            call(&loader, miscopied, "desk")
                .unwrap_err()
                .to_string()
                .contains(&version[..VERSION_PREFIX])
        );
        let mut wrong_dir = args.clone();
        wrong_dir["directory"] = json!(temp.path());
        assert!(call(&loader, wrong_dir, "desk").is_err());
        for path in [json!("../outside"), json!(resource)] {
            let mut invalid = args.clone();
            invalid["resource"] = path;
            assert!(call(&loader, invalid, "desk").is_err());
        }
        #[cfg(unix)]
        {
            let outside = temp.path().join("outside");
            std::fs::write(&outside, "outside").unwrap();
            std::os::unix::fs::symlink(outside, dir.join("escape")).unwrap();
            let mut invalid = args.clone();
            invalid["resource"] = json!("escape");
            assert!(call(&loader, invalid, "desk").is_err());
        }
        std::fs::write(&file, format!("{text} Edited in place.")).unwrap();
        assert!(call(&loader, args.clone(), "desk").is_err());
        args.as_object_mut().unwrap().retain(|key, _| key == "name");
        assert!(
            call(&loader, args.clone(), "desk")
                .unwrap()
                .contains("Edited in place.")
        );
        std::fs::write(
            &file,
            text.replacen("\n---\n", "\ndisable-model-invocation: true\n---\n", 1),
        )
        .unwrap();
        assert!(
            call(&loader, args, "desk").is_err(),
            "fresh manual-only policy wins over a stale catalog"
        );
    }
}
