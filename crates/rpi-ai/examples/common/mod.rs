use rpi_ai::*;
pub fn configured_client(
    capabilities: ModelCapabilities,
) -> Result<(Client, Model), Box<dyn std::error::Error>> {
    let api = match std::env::var("PROTOCOL").as_deref() {
        Ok("anthropic") => ApiKind::AnthropicMessages,
        Ok("openai") | Err(_) => ApiKind::OpenAiChat,
        Ok(_) => return Err("PROTOCOL must be openai or anthropic".into()),
    };
    let url = std::env::var("BASE_URL")?;
    let auth = match std::env::var("API_KEY") {
        Ok(key) => match api {
            ApiKind::OpenAiChat => Auth::Bearer(Secret::new(key)),
            ApiKind::AnthropicMessages => Auth::ApiKeyHeader {
                name: "x-api-key".into(),
                value: Secret::new(key),
            },
        },
        Err(_) => Auth::None,
    };
    let mut model = Model::new("example", std::env::var("MODEL")?, api);
    model.capabilities = capabilities;
    model.max_output_tokens = Some(
        std::env::var("MAX_TOKENS")
            .unwrap_or_else(|_| "1024".into())
            .parse()?,
    );
    let client = Client::builder()
        .provider(ProviderOptions::new("example", url, auth))
        .model(model.clone())
        .build()?;
    Ok((client, model))
}
pub fn input() -> Context {
    Context {
        messages: vec![Message::User(UserMessage {
            content: vec![UserContent::Text(
                std::env::args().nth(1).unwrap_or_else(|| "你好".into()),
            )],
        })],
        ..Default::default()
    }
}
