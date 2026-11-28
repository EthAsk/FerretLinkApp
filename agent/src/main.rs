//! Spike agent: connects out to the server, announces itself, and chats on stdin/stdout.
//! The pop-up chat window replaces stdin/stdout in a later phase.

use std::time::Duration;

use ferretlink_proto::{Msg, Role};
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio_tungstenite::tungstenite::Message;

async fn session(
    url: &str,
    creds: &ferretlink_client::Credentials,
    lines: &mut tokio::sync::mpsc::UnboundedReceiver<String>,
) -> Result<(), ferretlink_client::Error> {
    let (token, id) = (creds.secret.as_str(), creds.device_id.as_str());
    let ws = ferretlink_client::connect_device(url, creds).await?;
    let (mut tx, mut rx) = ws.split();

    let hello = Msg::Hello {
        device_id: id.into(),
        hostname: ferretlink_client::hostname(),
        os: std::env::consts::OS.into(),
        identity: String::new(),
    };
    tx.send(Message::Text(serde_json::to_string(&hello)?))
        .await?;
    eprintln!("connected as {id}");

    loop {
        tokio::select! {
            m = rx.next() => match m {
                Some(Ok(Message::Text(t))) => match serde_json::from_str::<Msg>(&t) {
                    Ok(Msg::Chat { from: Role::Tech, text, .. }) => println!("[tech] {text}"),
                    Ok(Msg::History { messages, .. }) => {
                        for l in messages {
                            let who = if l.from == Role::Tech { "tech" } else { "you" };
                            println!("[{who} @ {}] {}", l.ts, l.text);
                        }
                    }
                    Ok(Msg::Revoked) => {
                        eprintln!("this device was removed by your IT support; credentials deleted");
                        ferretlink_client::forget_credentials();
                        std::process::exit(0);
                    }
                    Ok(Msg::ShareRequest { tunnel_id, .. }) => {
                        eprintln!("screen share requested: declined (headless agent)");
                        let (url, token, id) = (url.to_string(), token.to_string(), id.to_string());
                        tokio::spawn(async move {
                            ferretlink_client::agent_tunnel_refuse(&url, &token, &id, &tunnel_id,
                                "this device has no FerretLink desktop app to share its screen").await;
                        });
                    }
                    Ok(Msg::OpenTunnel { tunnel_id, port }) => {
                        eprintln!("remote session requested on port {port}");
                        let (url, token, id) = (url.to_string(), token.to_string(), id.to_string());
                        tokio::spawn(async move {
                            match ferretlink_client::agent_tunnel(&url, &token, &id, &tunnel_id, port).await {
                                Ok(()) => eprintln!("remote session on port {port} ended"),
                                Err(e) => eprintln!("remote session on port {port} failed: {e}"),
                            }
                        });
                    }
                    _ => {}
                },
                Some(Ok(Message::Close(_))) | None => return Ok(()),
                Some(Err(e)) => return Err(e.into()),
                _ => {}
            },
            Some(line) = lines.recv() => {
                let m = Msg::Chat { device_id: id.into(), from: Role::Agent, text: line, ts: 0 };
                tx.send(Message::Text(serde_json::to_string(&m)?)).await?;
            }
        }
    }
}

#[tokio::main]
async fn main() {
    let url =
        std::env::var("FERRETLINK_URL").unwrap_or_else(|_| "ws://127.0.0.1:8443/agent/ws".into());
    let creds = match ferretlink_client::load_credentials() {
        Some(c) => c,
        None => {
            let Ok(key) = std::env::var("FERRETLINK_ENROL") else {
                eprintln!("Not enrolled. Set FERRETLINK_ENROL to an enrolment key from the FerretLink viewer.");
                std::process::exit(2);
            };
            match ferretlink_client::enrol(&url, &key).await {
                Ok(c) => {
                    eprintln!("enrolled as {}", c.device_id);
                    c
                }
                Err(e) => {
                    eprintln!("enrolment failed: {e}");
                    std::process::exit(2);
                }
            }
        }
    };

    let (ltx, mut lrx) = tokio::sync::mpsc::unbounded_channel::<String>();
    tokio::spawn(async move {
        let mut lines = BufReader::new(tokio::io::stdin()).lines();
        while let Ok(Some(l)) = lines.next_line().await {
            if !l.trim().is_empty() {
                let _ = ltx.send(l);
            }
        }
    });

    let mut delay = 1u64;
    loop {
        match session(&url, &creds, &mut lrx).await {
            Ok(()) => delay = 1,
            Err(e) => eprintln!("connection error: {e}"),
        }
        tokio::time::sleep(Duration::from_secs(delay)).await;
        delay = (delay * 2).min(30);
    }
}
