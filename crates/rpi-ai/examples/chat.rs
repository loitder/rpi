//! One complete real request; endpoints and credentials are supplied by the host.
mod common;
use rpi_ai::{RequestControl, RequestOptions};
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (client, model) = common::configured_client()?;
    let response = client
        .complete(
            &model,
            common::input(),
            RequestOptions::default(),
            RequestControl::default(),
        )
        .await?;
    println!("{}", response.text());
    Ok(())
}
