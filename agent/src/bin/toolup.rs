//! Test tool: add a file to the toolbox.
//! `FERRETLINK_URL=…/tech/ws FERRETLINK_TOKEN=… toolup NAME KIND FILE`
#[tokio::main]
async fn main() {
    let url = std::env::var("FERRETLINK_URL").expect("FERRETLINK_URL");
    let token = std::env::var("FERRETLINK_TOKEN").expect("FERRETLINK_TOKEN");
    let a: Vec<String> = std::env::args().skip(1).collect();
    let [name, kind, file] = &a[..] else {
        panic!("usage: toolup NAME KIND FILE")
    };
    let data = std::fs::read(file).expect("read file");
    let meta = ferretlink_proto::ToolUpload {
        name: name.clone(),
        kind: serde_json::from_value(serde_json::Value::String(kind.clone())).expect("kind"),
        size: data.len() as u64,
    };
    let reply = ferretlink_client::upload_tool(&url, &token, &meta, &data).await;
    println!("{reply:?}");
}
