//! Test tool: redeem a one-time support code and print the device ID.
//! `FERRETLINK_URL=ws://…/agent/ws FERRETLINK_CREDENTIALS_FILE=… redeemcli 123456`

#[tokio::main]
async fn main() {
    let url = std::env::var("FERRETLINK_URL").unwrap_or_else(|_| "ws://127.0.0.1:8443/agent/ws".into());
    let code = std::env::args().nth(1).unwrap_or_default();
    match ferretlink_client::redeem(&url, &code).await {
        Ok(c) => println!("{}", c.device_id),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}
