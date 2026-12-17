use crate::{SessionError, WorkspaceOptions, error};
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
};
use tokio::io::AsyncReadExt;

const MAX_RESOURCE_BYTES: u64 = 256 * 1024;

/// A discoverable skill. Its full instructions are loaded only when requested.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skill {
    /// Stable directory name used to select this skill.
    pub name: String,
    /// First Markdown paragraph or frontmatter description.
    pub description: String,
    /// Absolute path of the SKILL.md instructions.
    pub path: PathBuf,
}

impl Skill {
    /// Reads the current complete instructions, bounded to 256 KiB.
    ///
    /// # Errors
    /// Returns an error for inaccessible, oversized, or non-UTF-8 instructions.
    pub async fn load(&self) -> Result<String, SessionError> {
        read_resource(&self.path).await
    }

    /// Loads the skill instructions and formats them into the canonical prompt text.
    ///
    /// When `arguments` is provided and contains non-whitespace characters, it is
    /// appended after a blank line.
    ///
    /// # Errors
    /// Returns an error for inaccessible, oversized, or non-UTF-8 instructions.
    pub async fn expand(&self, arguments: Option<&str>) -> Result<String, SessionError> {
        let body = self.load().await?;
        let trimmed_body = body.trim_end();
        let args = arguments.filter(|arg| !arg.trim().is_empty());
        let text = match args {
            Some(args) => format!(
                "Use skill {} from {}:\n\n{}\n\n{}",
                self.name,
                self.path.display(),
                trimmed_body,
                args
            ),
            None => format!(
                "Use skill {} from {}:\n\n{}",
                self.name,
                self.path.display(),
                trimmed_body
            ),
        };
        Ok(text)
    }
}

/// Discovers project skills with nearest-directory precedence.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResourceCatalog {
    /// Skills ordered by name. Discovery does not activate their instructions.
    pub skills: Vec<Skill>,
}

impl ResourceCatalog {
    /// Loads injected global skill directories, project (`.agents/skills`, `.rpi/skills` in `cwd`
    /// ancestors) skills, and explicit directories in settings. Later sources override names.
    ///
    /// # Errors
    /// Missing directories are ignored; malformed or inaccessible resources fail.
    pub async fn discover(settings: &WorkspaceOptions) -> Result<Self, SessionError> {
        let mut skill_dirs = settings.global_skill_directories.clone();
        let mut ancestors: Vec<_> = settings.cwd.ancestors().collect();
        ancestors.reverse();
        for ancestor in ancestors {
            skill_dirs.push(ancestor.join(".agents/skills"));
            skill_dirs.push(ancestor.join(".rpi/skills"));
        }
        skill_dirs.extend(
            settings
                .skill_directories
                .iter()
                .map(|path| absolute(&settings.cwd, path)),
        );
        let mut seen_dirs = HashSet::new();
        let mut skills = BTreeMap::new();
        for directory in skill_dirs {
            let canonical = tokio::fs::canonicalize(&directory)
                .await
                .unwrap_or_else(|_| directory.clone());
            if !seen_dirs.insert(canonical) {
                continue;
            }
            for path in children(&directory).await? {
                let metadata = tokio::fs::metadata(&path)
                    .await
                    .map_err(|source| error::io(&path, source))?;
                if !metadata.is_dir() {
                    continue;
                }
                let skill_path = path.join("SKILL.md");
                match tokio::fs::metadata(&skill_path).await {
                    Ok(metadata) if metadata.is_file() => {}
                    Ok(_) => continue,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(source) => return Err(error::io(&skill_path, source)),
                }
                let name = filename(&path)?;
                let content = read_resource(&skill_path).await?;
                skills.insert(
                    name.clone(),
                    Skill {
                        name,
                        description: description(&content),
                        path: skill_path,
                    },
                );
            }
        }
        Ok(Self {
            skills: skills.into_values().collect(),
        })
    }
}

fn absolute(cwd: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_owned()
    } else {
        cwd.join(path)
    }
}

fn filename(path: &Path) -> Result<String, SessionError> {
    path.file_name()
        .and_then(|value| value.to_str())
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| SessionError::Invalid(format!("invalid skill name: {}", path.display())))
}

async fn children(directory: &Path) -> Result<Vec<PathBuf>, SessionError> {
    let mut entries = match tokio::fs::read_dir(directory).await {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => return Err(error::io(directory, source)),
    };
    let mut paths = Vec::new();
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|source| error::io(directory, source))?
    {
        paths.push(entry.path());
    }
    paths.sort();
    Ok(paths)
}

async fn read_resource(path: &Path) -> Result<String, SessionError> {
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|source| error::io(path, source))?;
    let mut content = String::new();
    file.take(MAX_RESOURCE_BYTES + 1)
        .read_to_string(&mut content)
        .await
        .map_err(|source| error::io(path, source))?;
    if content.len() as u64 > MAX_RESOURCE_BYTES {
        return Err(SessionError::Invalid(format!(
            "{} exceeds 256 KiB",
            path.display()
        )));
    }
    Ok(content)
}

fn description(content: &str) -> String {
    if let Some(frontmatter) = content
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---").map(|(head, _)| head))
    {
        let mut lines = frontmatter.lines();
        while let Some(line) = lines.next() {
            if let Some(value) = line.strip_prefix("description:") {
                let value = value.trim();
                if matches!(value, ">" | ">-" | "|" | "|-") {
                    return lines
                        .take_while(|line| line.starts_with([' ', '\t']))
                        .map(str::trim)
                        .collect::<Vec<_>>()
                        .join(" ");
                }
                return value.trim_matches(['\'', '"']).to_owned();
            }
        }
    }
    content
        .lines()
        .find(|line| !line.trim().is_empty() && !line.starts_with('#') && *line != "---")
        .unwrap_or_default()
        .to_owned()
}
