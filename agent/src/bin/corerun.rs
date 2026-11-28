//! Test tool: run the endpoint core headless (no tray app), printing what it
//! would show the user. `FERRETLINK_URL=ws://…/agent/ws
//! FERRETLINK_CREDENTIALS_FILE=… corerun [--enrol KEY]`
#[tokio::main]
async fn main() {
    let (events, mut rx) = tokio::sync::broadcast::channel(64);
    let (_commands_tx, commands) = tokio::sync::mpsc::unbounded_channel();
    let cfg = ferretlink_core::Config {
        url: std::env::var("FERRETLINK_URL").expect("FERRETLINK_URL"),
        launch_key: ferretlink_core::enrol_key_from_launch(),
        screen: std::sync::Arc::new(ferretlink_core::LocalScreen),
    };
    tokio::spawn(async move {
        while let Ok(e) = rx.recv().await {
            eprintln!("{}", serde_json::to_string(&e).unwrap_or_default());
        }
    });
    ferretlink_core::run(cfg, events, commands).await;
}
