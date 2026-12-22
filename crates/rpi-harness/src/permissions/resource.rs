use rpi_ai::ToolCall;
use rpi_protocol::{ApprovalScope, ToolOrigin};
use std::{
    io,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Resource {
    pub target: Option<PathBuf>,
    pub scope: ApprovalScope,
    pub inside: bool,
    pub readable: bool,
    pub resolved: bool,
}
impl Resource {
    pub async fn resolve(cwd: &Path, call: &ToolCall, origin: &ToolOrigin) -> Self {
        let builtin = matches!(origin, ToolOrigin::Builtin);
        let readable = builtin && matches!(call.name.as_str(), "read" | "grep" | "find" | "ls");
        let file = builtin
            && matches!(
                call.name.as_str(),
                "read" | "grep" | "find" | "ls" | "edit" | "write"
            );
        if let Some(raw_path) = call.arguments.get("path").and_then(|v| v.as_str())
            && raw_path.starts_with("artifact://")
        {
            if builtin && call.name == "read" && rpi_policy::is_valid_artifact_uri(raw_path) {
                return Self {
                    target: None,
                    scope: ApprovalScope::Path {
                        path: raw_path.to_owned(),
                    },
                    inside: true,
                    readable: true,
                    resolved: true,
                };
            }
            return Self {
                target: None,
                scope: ApprovalScope::Arguments {
                    arguments: call.arguments.clone(),
                },
                inside: false,
                readable: false,
                resolved: false,
            };
        }
        if file {
            let path = call
                .arguments
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or(".");
            return match resolve_path(&cwd.join(path)).await {
                Ok(target) => Self {
                    inside: target.starts_with(cwd),
                    scope: ApprovalScope::Path {
                        path: target.display().to_string(),
                    },
                    target: Some(target),
                    readable,
                    resolved: true,
                },
                Err(_) => Self {
                    target: None,
                    scope: ApprovalScope::Arguments {
                        arguments: call.arguments.clone(),
                    },
                    inside: false,
                    readable,
                    resolved: false,
                },
            };
        }
        let scope = if builtin && call.name == "bash" {
            ApprovalScope::Command {
                command: call
                    .arguments
                    .get("command")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .into(),
            }
        } else {
            ApprovalScope::Arguments {
                arguments: call.arguments.clone(),
            }
        };
        Self {
            target: None,
            scope,
            inside: false,
            readable: false,
            resolved: true,
        }
    }
}
// Resolve existing ancestors before adding missing components. In particular,
// never lexically remove `..` before resolving a preceding symlink.
async fn resolve_path(path: &Path) -> io::Result<PathBuf> {
    let mut current = PathBuf::new();
    for component in path.components() {
        use std::path::Component;
        match component {
            Component::ParentDir => {
                current.pop();
            }
            Component::CurDir => {}
            other => {
                current.push(other.as_os_str());
                match tokio::fs::canonicalize(&current).await {
                    Ok(resolved) => current = resolved,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        // A dangling link must not masquerade as a new file.
                        if tokio::fs::symlink_metadata(&current).await.is_ok() {
                            return Err(e);
                        }
                    }
                    Err(e) => return Err(e),
                }
            }
        }
    }
    Ok(current)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[tokio::test]
    async fn symlink_parent_components_missing_paths_and_dangling_links_are_distinct() {
        let root = tempfile::tempdir().unwrap();
        let external = tempfile::tempdir().unwrap();
        tokio::fs::create_dir(external.path().join("nested"))
            .await
            .unwrap();
        std::os::unix::fs::symlink(external.path().join("nested"), root.path().join("link"))
            .unwrap();
        assert_eq!(
            resolve_path(&root.path().join("link/../new/file"))
                .await
                .unwrap(),
            external.path().canonicalize().unwrap().join("new/file")
        );
        std::os::unix::fs::symlink("missing", root.path().join("dangling")).unwrap();
        assert!(resolve_path(&root.path().join("dangling")).await.is_err());
        assert_eq!(
            resolve_path(&root.path().join("new/file")).await.unwrap(),
            root.path().canonicalize().unwrap().join("new/file")
        );
    }
}
