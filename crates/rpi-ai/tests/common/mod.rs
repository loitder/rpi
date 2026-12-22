use rpi_ai::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::oneshot,
    task::JoinHandle,
};
pub struct Mock {
    pub url: String,
    pub calls: Arc<AtomicUsize>,
    pub request: oneshot::Receiver<String>,
    task: JoinHandle<()>,
}
impl Drop for Mock {
    fn drop(&mut self) {
        self.task.abort();
    }
}
pub async fn mock(status: u16, content_type: &str, body: &str, split: usize) -> Mock {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let calls = Arc::new(AtomicUsize::new(0));
    let server_calls = calls.clone();
    let (tx, rx) = oneshot::channel();
    let body = body.as_bytes().to_vec();
    let content_type = content_type.to_owned();
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        server_calls.fetch_add(1, Ordering::SeqCst);
        let mut request = vec![];
        loop {
            let mut chunk = [0; 4096];
            let n = socket.read(&mut chunk).await.unwrap();
            if n == 0 {
                return;
            }
            request.extend_from_slice(&chunk[..n]);
            if let Some(pos) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&request[..pos]).to_lowercase();
                let length = headers
                    .lines()
                    .find_map(|s| s.strip_prefix("content-length: "))
                    .unwrap()
                    .parse::<usize>()
                    .unwrap();
                if request.len() >= pos + 4 + length {
                    break;
                }
            }
        }
        let _ = tx.send(String::from_utf8(request).unwrap());
        let header = format!(
            "HTTP/1.1 {status} Response\r\nContent-Type: {content_type}\r\nTransfer-Encoding: chunked\r\nx-request-id: fixture-request\r\nConnection: close\r\n\r\n"
        );
        if socket.write_all(header.as_bytes()).await.is_err() {
            return;
        }
        for bytes in body.chunks(split.max(1)) {
            let frame = format!("{:x}\r\n", bytes.len());
            if socket.write_all(frame.as_bytes()).await.is_err()
                || socket.write_all(bytes).await.is_err()
                || socket.write_all(b"\r\n").await.is_err()
            {
                return;
            }
        }
        let _ = socket.write_all(b"0\r\n\r\n").await;
    });
    Mock {
        url,
        calls,
        request: rx,
        task,
    }
}
pub fn setup(url: &str, api: ApiKind) -> (Client, Model) {
    let mut model = Model::new("fixture", "fixture-model", api);
    model.capabilities = ModelCapabilities {
        image_input: true,
        tool_calling: true,
        reasoning: false,
    };
    model.max_output_tokens = Some(128);
    let client = Client::builder()
        .provider(ProviderOptions::new(
            "fixture",
            url,
            Auth::Bearer(Secret::new("fixture-secret")),
        ))
        .model(model.clone())
        .build()
        .unwrap();
    (client, model)
}
pub fn input() -> Context {
    Context {
        system: vec![SystemBlock::new("instruction")],
        messages: vec![Message::User(UserMessage {
            content: vec![UserContent::Text("hello".into())],
        })],
        ..Default::default()
    }
}
pub fn sse(events: &[serde_json::Value]) -> String {
    events
        .iter()
        .map(|v| format!("event: {}\ndata: {v}\n\n", v["type"].as_str().unwrap()))
        .collect()
}
