use crate::WorkspaceOptions;
use rpi_agent::RegisteredTool;
use rpi_protocol::ToolOrigin;

#[derive(Debug, Default)]
pub(crate) struct Registry(Vec<(RegisteredTool, ToolOrigin)>);
impl Registry {
    pub fn new(settings: &WorkspaceOptions, tools: &[RegisteredTool]) -> Self {
        let mut result = Self::default();
        for (tool, _) in tools.iter().zip(&settings.builtin_tools) {
            result.0.push((tool.clone(), ToolOrigin::Builtin));
        }
        for extension in &settings.extensions {
            for tool in &extension.tools {
                let origin = extension
                    .origins
                    .iter()
                    .find(|(handle, _)| handle.same_registration(tool))
                    .map(|(_, origin)| origin.clone())
                    .unwrap_or_else(|| ToolOrigin::Extension {
                        name: extension.name.clone(),
                    });
                result.0.push((tool.clone(), origin));
            }
        }
        result
    }
    pub fn origin(&self, tool: &RegisteredTool) -> ToolOrigin {
        self.0
            .iter()
            .find(|(registered, _)| registered.same_registration(tool))
            .map(|(_, origin)| origin.clone())
            .unwrap_or(ToolOrigin::Dynamic)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rpi_ai::Tool;
    use serde_json::json;

    fn tool(name: &str) -> RegisteredTool {
        rpi_agent::DynamicTool::new(
            Tool {
                name: name.into(),
                description: "fixture".into(),
                parameters: json!({"type":"object"}),
            },
            |_, _| Box::pin(async { Ok(rpi_agent::AgentToolResult::text("ok")) }),
        )
        .into()
    }
    #[test]
    fn mcp_provenance_follows_registration_and_connection_not_name_prefixes() {
        let actual = tool("server_read");
        let replacement = tool("server_read");
        let provenance = ToolOrigin::Mcp {
            server: "server".into(),
            tool: "read".into(),
            connection: "connection-a".into(),
        };
        let mut extension = crate::Extension::new("arbitrary label");
        extension.tools.push(actual.clone());
        extension.origins.push((actual.clone(), provenance.clone()));
        let mut settings = WorkspaceOptions::new(".");
        settings.builtin_tools.clear();
        settings.extensions.push(extension);
        let registry = Registry::new(&settings, std::slice::from_ref(&actual));
        assert_eq!(registry.origin(&actual.clone()), provenance);
        assert_eq!(registry.origin(&replacement), ToolOrigin::Dynamic);
        assert!(
            crate::ToolSelector::Mcp {
                server: "server".into(),
                tool: "read".into()
            }
            .matches("unrelated_display_name", &provenance)
        );
        assert!(
            !crate::ToolSelector::Mcp {
                server: "another-server".into(),
                tool: "read".into()
            }
            .matches("server_read", &provenance)
        );
    }
}
