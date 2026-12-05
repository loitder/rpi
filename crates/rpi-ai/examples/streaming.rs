//! Real-time text followed by the complete response from the same request.
mod common;
use rpi_ai::{ContentDelta, RequestControl, RequestOptions, StreamEvent};
use std::io::Write;
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (client, model) = common::configured_client(Default::default())?;
    let mut stream = client.stream(
        &model,
        common::input(),
        RequestOptions {
            max_tokens: model.max_output_tokens,
            ..Default::default()
        },
        RequestControl::default(),
    )?;
    while let Some(event) = stream.next().await {
        if let StreamEvent::BlockDelta {
            delta: ContentDelta::Text(text),
            ..
        } = event?
        {
            print!("{text}");
            std::io::stdout().flush()?;
        }
    }
    let message = stream.finish().await?;
    println!(
        "\nstop={:?}, usage={:?}",
        message.stop_reason, message.usage
    );
    Ok(())
}
