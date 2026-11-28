//! Test client standing in for the viewer's remote-session button:
//! `tunnelcli <device_id> <port>` listens on 127.0.0.1 and tunnels to that
//! port on the device (one connection).

#[tokio::main]
async fn main() -> Result<(), ferretlink_client::Error> {
    let mut args = std::env::args().skip(1);
    let (Some(device), Some(port)) = (args.next(), args.next()) else {
        eprintln!("usage: tunnelcli <device_id> <port>");
        std::process::exit(2);
    };
    let port: u16 = port.parse()?;
    let url =
        std::env::var("FERRETLINK_URL").unwrap_or_else(|_| "ws://127.0.0.1:8443/tech/ws".into());
    let token = std::env::var("FERRETLINK_TOKEN").expect("FERRETLINK_TOKEN is required");
    let (local, handle) =
        ferretlink_client::serve_local_tunnel(&url, &token, &device, port).await?;
    println!("127.0.0.1:{local}");
    handle.await?;
    Ok(())
}
