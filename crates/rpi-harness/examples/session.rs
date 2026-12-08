//! Native embedding: repeated runs share one session-owned memory history.
use rpi_ai::{ApiKind, Auth, Client, Model, ProviderConfig, Secret};
use rpi_harness::{Runtime, SessionPersistence, SessionSettings, SessionSpec};
use rpi_protocol::PromptInput;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut model = Model::new("example", std::env::var("MODEL")?, ApiKind::OpenAiChat);
    model.capabilities.tool_calling = true;
    model.max_output_tokens = Some(4096);
    let auth = std::env::var("API_KEY").map_or(Auth::None, |key| Auth::Bearer(Secret::new(key)));
    let client = Client::builder()
        .provider(ProviderConfig::new(
            "example",
            std::env::var("BASE_URL")?,
            auth,
        ))
        .model(model.clone())
        .build()?;
    let runtime = Runtime::new();
    let session = runtime
        .create_session(
            SessionSpec::new(
                client,
                model,
                SessionSettings::new(std::env::current_dir()?),
            ),
            SessionPersistence::Memory,
        )
        .await?;
    let prompts: Vec<_> = std::env::args().skip(1).collect();
    let prompts = if prompts.is_empty() {
        vec!["Read README.md and describe the project.".into()]
    } else {
        prompts
    };
    for text in prompts {
        let run_id = session.submit(PromptInput { text }).await?;
        // A caller may cancel this run from another task using the same handle.
        // Always await settlement so started tools finish their cleanup.
        let result = session.wait(run_id).await?;
        println!("{}", result.text);
        eprintln!(
            "run {:?}: {:?}; {} history messages",
            result.run_id,
            result.outcome,
            session.snapshot().messages.len()
        );
    }
    runtime.shutdown().await?;
    Ok(())
}
