//! Native multi-session embedding with independent working directories and control.
use rpi_ai::{ApiKind, Auth, Client, Model, ProviderConfig, Secret};
use rpi_harness::{Runtime, SessionPersistence, SessionSettings, SessionSpec};
use rpi_protocol::PromptInput;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let paths: Vec<_> = std::env::args().skip(1).collect();
    if paths.len() != 2 {
        return Err(
            "usage: cargo run -p rpi-harness --example runtime -- FIRST_CWD SECOND_CWD".into(),
        );
    }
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
    let first = runtime
        .create_session(
            SessionSpec::new(
                client.clone(),
                model.clone(),
                SessionSettings::new(&paths[0]),
            ),
            SessionPersistence::Memory,
        )
        .await?;
    let second = runtime
        .create_session(
            SessionSpec::new(client, model, SessionSettings::new(&paths[1])),
            SessionPersistence::Memory,
        )
        .await?;
    let (left, right) = tokio::join!(
        first.submit(PromptInput {
            text: "Read README.md and describe this project.".into()
        }),
        second.submit(PromptInput {
            text: "Read README.md and describe this project.".into()
        }),
    );
    let (left, right) = (left?, right?);
    // Handles read immutable views while the session tasks drive execution.
    for snapshot in runtime.list().await {
        eprintln!(
            "{}: {:?} in {}",
            snapshot.session_id,
            snapshot.status,
            snapshot.cwd.display()
        );
    }
    let (left, right) = tokio::join!(first.wait(left), second.wait(right));
    // Always await host shutdown, including after an individual run failed.
    runtime.shutdown().await?;
    println!("{}: {}", first.session_id(), left?.text);
    println!("{}: {}", second.session_id(), right?.text);
    Ok(())
}
