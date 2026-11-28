//! Test tool: the technician's side of a shell (backstage) session. Sends one
//! command line, prints the terminal output for a few seconds and leaves.
//! `FERRETLINK_URL=ws://…/tech/ws FERRETLINK_TOKEN=… shellcli DEVICE 'COMMAND'`
use ferretlink_client::{Message, HDR_DEVICE, HDR_PORT};
use ferretlink_native::msg::{ToApp, ToDevice};
use futures_util::{SinkExt, StreamExt};
use std::time::Duration;

#[tokio::main]
async fn main() -> Result<(), ferretlink_client::Error> {
    let url = std::env::var("FERRETLINK_URL")?.replace("/tech/ws", "/tech/tunnel");
    let token = std::env::var("FERRETLINK_TOKEN")?;
    let mut args = std::env::args().skip(1);
    let (Some(device), Some(command)) = (args.next(), args.next()) else {
        return Err("usage: shellcli DEVICE 'COMMAND'".into());
    };
    let port = ferretlink_proto::NATIVE_BACKSTAGE_PORT.to_string();
    let mut ws = ferretlink_client::connect_with(
        &url,
        &token,
        &[(HDR_DEVICE, device), (HDR_PORT, port)],
    )
    .await?;
    let hello = ferretlink_native::AppHello::new();
    ws.send(Message::Binary(hello.message().to_vec())).await?;
    let reply = loop {
        match tokio::time::timeout(Duration::from_secs(20), ws.next()).await? {
            Some(Ok(Message::Binary(b))) => break b,
            Some(Ok(Message::Close(f))) => return Err(format!("closed: {f:?}").into()),
            Some(Ok(_)) => {}
            other => return Err(format!("ended: {other:?}").into()),
        }
    };
    let (session, _device_key) = hello.finish(&reply)?;
    let (mut sealer, mut opener) = session.split();
    for m in [
        ToDevice::TermSize { cols: 120, rows: 40 },
        ToDevice::TermInput(format!("{command}\r").into_bytes()),
    ] {
        ws.send(Message::Binary(sealer.seal(&m.encode()))).await?;
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while let Ok(Some(Ok(m))) = tokio::time::timeout_at(deadline, ws.next()).await {
        if let Message::Binary(b) = m {
            if let Some(ToApp::Term(t)) = ToApp::decode(&opener.open(&b)?) {
                print!("{}", String::from_utf8_lossy(&t));
            }
        }
    }
    println!();
    let _ = ws.close(None).await;
    Ok(())
}
