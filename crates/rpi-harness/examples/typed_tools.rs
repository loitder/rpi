//! Offline embedding: define a typed tool, compose builtins and replace a name.
use rpi_agent::{AgentToolResult, BoxFuture, Tool, ToolContext, ToolError};
use rpi_harness::{
    Extension, WorkspaceOptions,
    tools::{BuiltinTool, CapturedOutput},
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GreetingParams {
    /// Name to greet.
    #[schemars(length(min = 1))]
    name: String,
}

#[derive(Debug)]
struct GreetingTool {
    name: &'static str,
}
impl Tool for GreetingTool {
    type Params = GreetingParams;
    fn name(&self) -> &str {
        self.name
    }
    fn description(&self) -> &str {
        "Return a greeting for a name."
    }
    fn execute(
        &self,
        params: GreetingParams,
        _: ToolContext,
    ) -> BoxFuture<'_, Result<AgentToolResult, ToolError>> {
        Box::pin(async move {
            let output = CapturedOutput::text(&format!("Hello, {}!", params.name), 4096).await?;
            Ok(AgentToolResult {
                content: output.display(),
                details: Some(json!({"bytes":output.bytes(), "artifact":output.artifact()})),
                ..Default::default()
            })
        })
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cwd = std::env::current_dir()?;

    // A compiled tool needs no changes to the harness's dispatcher.
    let mut extension = Extension::new("greetings");
    extension.add_tool(GreetingTool { name: "greet" });
    let mut selected = WorkspaceOptions::new(&cwd);
    selected.builtin_tools = vec![BuiltinTool::Read];
    selected.extensions.push(extension);

    // To replace an existing name, first omit its builtin.
    let mut replacement = WorkspaceOptions::new(&cwd);
    replacement
        .builtin_tools
        .retain(|tool| *tool != BuiltinTool::Read);
    let mut extension = Extension::new("custom-read");
    extension.add_tool(GreetingTool { name: "read" });
    replacement.extensions.push(extension);

    // Applications may also run exclusively with extension/MCP tools.
    let mut inspection = WorkspaceOptions::new(&cwd);
    inspection.builtin_tools = BuiltinTool::read_only();

    let mut custom_only = WorkspaceOptions::new(cwd);
    custom_only.builtin_tools.clear();
    println!("selected builtins: {:?}", selected.builtin_tools);
    println!("replacement builtins: {:?}", replacement.builtin_tools);
    println!("custom-only builtins: {:?}", custom_only.builtin_tools);
    println!("read-only builtins: {:?}", inspection.builtin_tools);
    Ok(())
}
