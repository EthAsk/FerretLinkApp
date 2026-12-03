//! Test tool: check a signed update list and download the new build.
//! `updatecli MANIFEST_URL CURRENT_VERSION KIND [OUT_FILE]`

#[tokio::main]
async fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 4 {
        eprintln!("usage: updatecli MANIFEST_URL CURRENT_VERSION KIND [OUT_FILE]");
        std::process::exit(2);
    }
    match ferretlink_client::update::check(&a[1], &a[2], &a[3]).await {
        Ok(None) => println!("up to date"),
        Ok(Some((version, artifact))) => {
            println!("new version {version}");
            match ferretlink_client::update::download(&artifact).await {
                Ok(bytes) => {
                    println!("downloaded {} bytes, checks out", bytes.len());
                    if let Some(out) = a.get(4) {
                        std::fs::write(out, bytes).expect("write");
                    }
                }
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            }
        }
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}
