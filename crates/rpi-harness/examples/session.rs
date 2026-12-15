//! Native embedding: repeated runs share one session-owned memory history.
use rpi_ai::{ApiKind, Auth, Client, Model, ProviderOptions, Secret};
use rpi_harness::{Runtime, SessionOptions, WorkspaceOptions};
use rpi_protocol::Input;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut model = Model::new("example", std::env::var("MODEL")?, ApiKind::OpenAiChat);
    model.capabilities.tool_calling = true;
    model.max_output_tokens = Some(4096);
    let auth = std::env::var("API_KEY").map_or(Auth::None, |key| Auth::Bearer(Secret::new(key)));
    let client = Client::builder()
        .provider(ProviderOptions::new(
            "example",
            std::env::var("BASE_URL")?,
            auth,
        ))
        .model(model.clone())
        .build()?;
    let runtime = Runtime::new();
    let session = runtime
        .create_session(SessionOptions {
            workspace: trusted_workspace(std::env::current_dir()?),
            ..SessionOptions::new(client, model)
        })
        .await?;
    let prompts: Vec<_> = std::env::args().skip(1).collect();
    let prompts = if prompts.is_empty() {
        vec!["Read README.md and describe the project.".into()]
    } else {
        prompts
    };
    for text in prompts {
        let run = session.submit(Input::from(text)).await?;
        // A caller may cancel this run from another task using the same handle.
        // Always await settlement so started tools finish their cleanup.
        let result = session.wait(&run.id).await?;
        println!("{}", result.output_text.as_deref().unwrap_or(""));
        eprintln!(
            "run {}: {:?}; {} history items",
            result.id,
            result.status,
            session.snapshot().items.len()
        );
    }
    runtime.shutdown().await?;
    Ok(())
}

fn trusted_workspace(cwd: impl Into<std::path::PathBuf>) -> WorkspaceOptions {
    let mut settings = WorkspaceOptions::new(cwd);
    // This example has no approval UI and explicitly trusts the project.
    settings.permissions.mode = rpi_harness::ApprovalMode::AutoApprove;
    settings
}
