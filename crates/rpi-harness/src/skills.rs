use crate::{SessionError, WorkspaceOptions, error};
use std::{
    collections::BTreeMap,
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
}

/// A reusable Markdown prompt with an optional argument placeholder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptTemplate {
    /// File stem used to invoke the template.
    pub name: String,
    /// Source file for inspection and diagnostics.
    pub path: PathBuf,
    /// Template text; `{{arguments}}` expands to the supplied text.
    pub content: String,
}

impl PromptTemplate {
    /// Expands a template. Arguments append when no placeholder was supplied.
    pub fn expand(&self, arguments: &str) -> String {
        if self.content.contains("{{arguments}}") {
            self.content.replace("{{arguments}}", arguments)
        } else if arguments.is_empty() {
            self.content.clone()
        } else {
            format!("{}\n\n{arguments}", self.content)
        }
    }
}

/// Discovers project skills and prompt templates with nearest-directory precedence.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResourceCatalog {
    /// Skills ordered by name. Discovery does not activate their instructions.
    pub skills: Vec<Skill>,
    /// Prompt templates ordered by name.
    pub templates: Vec<PromptTemplate>,
}

impl ResourceCatalog {
    /// Loads `.agents/skills`, `.rpi/skills` and `.rpi/prompts` in cwd ancestors,
    /// followed by explicit directories in settings. Later sources override names.
    ///
    /// # Errors
    /// Missing directories are ignored; malformed or inaccessible resources fail.
    pub async fn discover(settings: &WorkspaceOptions) -> Result<Self, SessionError> {
        let mut ancestors: Vec<_> = settings.cwd.ancestors().collect();
        ancestors.reverse();
        let mut skill_dirs = Vec::new();
        let mut template_dirs = Vec::new();
        for ancestor in ancestors {
            skill_dirs.push(ancestor.join(".agents/skills"));
            skill_dirs.push(ancestor.join(".rpi/skills"));
            template_dirs.push(ancestor.join(".rpi/prompts"));
        }
        skill_dirs.extend(
            settings
                .skill_directories
                .iter()
                .map(|path| absolute(&settings.cwd, path)),
        );
        template_dirs.extend(
            settings
                .template_directories
                .iter()
                .map(|path| absolute(&settings.cwd, path)),
        );
        let mut skills = BTreeMap::new();
        let mut templates = BTreeMap::new();
        for directory in skill_dirs {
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
        for directory in template_dirs {
            for path in children(&directory).await? {
                if path.extension().is_none_or(|extension| extension != "md") {
                    continue;
                }
                let metadata = tokio::fs::metadata(&path)
                    .await
                    .map_err(|source| error::io(&path, source))?;
                if !metadata.is_file() {
                    continue;
                }
                let name = path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .ok_or_else(|| {
                        SessionError::Invalid(format!("invalid template name: {}", path.display()))
                    })?
                    .to_owned();
                let content = read_resource(&path).await?;
                templates.insert(
                    name.clone(),
                    PromptTemplate {
                        name,
                        path,
                        content,
                    },
                );
            }
        }
        Ok(Self {
            skills: skills.into_values().collect(),
            templates: templates.into_values().collect(),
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
