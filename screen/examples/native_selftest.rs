//! Encode a few seconds of the screen with the native engine:
//! `cargo run -p ferretlink-screen --example native_selftest -- out.h264 6`
fn main() {
    let mut a = std::env::args().skip(1);
    let path = a.next().unwrap_or_else(|| "selftest.h264".into());
    let secs = a.next().and_then(|s| s.parse().ok()).unwrap_or(6);
    match ferretlink_screen::native_selftest(std::path::Path::new(&path), secs) {
        Ok(s) => println!("{s}"),
        Err(e) => {
            eprintln!("selftest failed: {e}");
            std::process::exit(1);
        }
    }
}
