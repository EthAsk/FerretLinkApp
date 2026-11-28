//! Test tool: send technician messages (JSON, one per argument) and print
//! what comes back for a second after each.
//! `FERRETLINK_URL=… FERRETLINK_TOKEN=… techjson '{"type":"list_enrol_keys"}'`
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message;

#[tokio::main]
async fn main() {
    let url = std::env::var("FERRETLINK_URL").expect("FERRETLINK_URL");
    let token = std::env::var("FERRETLINK_TOKEN").unwrap_or_default();
    // FERRETLINK_COOKIE: connect like the web admin (cookie and Origin) instead.
    let ws = if let Ok(cookie) = std::env::var("FERRETLINK_COOKIE") {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let mut req = url.as_str().into_client_request().expect("url");
        let origin = url
            .replacen("ws://", "http://", 1)
            .replacen("wss://", "https://", 1);
        let origin = origin.trim_end_matches("/tech/ws").to_string();
        req.headers_mut()
            .insert("Cookie", format!("fl_session={cookie}").parse().unwrap());
        req.headers_mut().insert("Origin", origin.parse().unwrap());
        tokio_tungstenite::connect_async(req)
            .await
            .expect("connect")
            .0
    } else {
        ferretlink_client::connect(&url, &token)
            .await
            .expect("connect")
    };
    let (mut tx, mut rx) = ws.split();
    let mut msgs: Vec<String> = std::env::args().skip(1).collect();
    msgs.insert(0, String::new());
    let wait: u64 = std::env::var("FERRETLINK_WAIT_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(800);
    for m in msgs {
        if !m.is_empty() {
            tx.send(Message::Text(m)).await.expect("send");
        }
        let deadline = tokio::time::sleep(std::time::Duration::from_millis(wait));
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                _ = &mut deadline => break,
                m = rx.next() => match m {
                    Some(Ok(Message::Text(t))) => println!("{t}"),
                    Some(Ok(_)) => {}
                    _ => { println!("(server closed the connection)"); return; }
                },
            }
        }
    }
}
