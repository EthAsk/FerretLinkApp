//! Local check: serve this machine's screen to the viewer's VNC client.
//! `cargo run -p ferretlink-screen --example selftest`
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn session(port: u16, password: &str) -> Result<(u16, u16, usize), String> {
    let (tx, rx) = mpsc::channel();
    let params = ferretlink_remote::Params {
        local_port: port,
        username: String::new(),
        password: password.into(),
        domain: None,
        width: 0,
        height: 0,
    };
    let stats = std::sync::Arc::new(std::sync::Mutex::new((0u16, 0u16, 0usize)));
    let s2 = stats.clone();
    let t = std::thread::spawn(move || {
        ferretlink_remote::vnc::run(params, rx, move |ev| match ev {
            ferretlink_remote::Event::Connected { width, height } => {
                let mut s = s2.lock().unwrap();
                s.0 = width;
                s.1 = height;
            }
            ferretlink_remote::Event::Frame { .. } => s2.lock().unwrap().2 += 1,
        })
    });
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(4) && !t.is_finished() {
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = tx.send(ferretlink_remote::Input::Disconnect);
    let r = t.join().unwrap();
    let s = *stats.lock().unwrap();
    r.map(|_| s)
}

#[tokio::main]
async fn main() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (sock, _) = listener.accept().await.unwrap();
            let (_stop_tx, stop_rx) = tokio::sync::watch::channel(false);
            tokio::spawn(async move {
                let r = ferretlink_screen::serve(sock, "Tenant42".into(), stop_rx).await;
                eprintln!("server: {r:?}");
                drop(_stop_tx);
            });
        }
    });
    let good = tokio::task::spawn_blocking(move || session(port, "Tenant42"))
        .await
        .unwrap();
    println!("right password: {good:?}  (width, height, frames)");
    let bad = tokio::task::spawn_blocking(move || session(port, "nope"))
        .await
        .unwrap();
    println!("wrong password: {bad:?}");
}
