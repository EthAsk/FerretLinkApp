//! Test client standing in for the technician viewer.
//! Type `<device_id> <message>` to chat with an agent; incoming chat is printed.

use ferretlink_proto::{Msg, Role};
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio_tungstenite::tungstenite::Message;

#[tokio::main]
async fn main() -> Result<(), ferretlink_client::Error> {
    let url =
        std::env::var("FERRETLINK_URL").unwrap_or_else(|_| "ws://127.0.0.1:8443/tech/ws".into());
    let token = std::env::var("FERRETLINK_TOKEN").expect("FERRETLINK_TOKEN is required");
    let ws = ferretlink_client::connect(&url, &token).await?;
    let (mut tx, mut rx) = ws.split();
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    loop {
        tokio::select! {
            m = rx.next() => match m {
                Some(Ok(Message::Text(t))) => {
                    if let Ok(Msg::Chat { device_id, from, text, .. }) = serde_json::from_str::<Msg>(&t) {
                        let who = if from == Role::Agent { "agent" } else { "tech" };
                        println!("{device_id} [{who}] {text}");
                    }
                }
                Some(Ok(_)) => {}
                _ => break,
            },
            l = lines.next_line() => match l? {
                Some(l) => if let Some((id, text)) = l.split_once(' ') {
                    let m = Msg::Chat { device_id: id.into(), from: Role::Tech, text: text.into(), ts: 0 };
                    tx.send(Message::Text(serde_json::to_string(&m)?)).await?;
                },
                None => break,
            },
        }
    }
    Ok(())
}
