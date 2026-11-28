//! Test tool: the technician's side of a file session.
//! `FERRETLINK_URL=ws://…/tech/ws FERRETLINK_TOKEN=… filescli DEVICE OP ARGS…`
//! OP: list PATH | get PATH OUT | put DIR NAME FILE [overwrite] |
//!     mkdir DIR NAME | delete PATH | rename PATH NAME
use ferretlink_client::{Message, HDR_DEVICE, HDR_PORT};
use ferretlink_proto::files::{Reply, Request, CHUNK};
use futures_util::{SinkExt, StreamExt};

async fn next(ws: &mut ferretlink_client::Ws) -> Vec<u8> {
    loop {
        match ws.next().await {
            Some(Ok(Message::Binary(b))) => return b,
            Some(Ok(Message::Close(f))) => {
                eprintln!("closed: {f:?}");
                std::process::exit(2)
            }
            Some(Ok(_)) => {}
            other => {
                eprintln!("ended: {other:?}");
                std::process::exit(2)
            }
        }
    }
}

async fn reply(ws: &mut ferretlink_client::Ws) -> Reply {
    let r: Reply = serde_json::from_slice(&next(ws).await).expect("reply");
    println!("{}", serde_json::to_string(&r).unwrap());
    r
}

#[tokio::main]
async fn main() {
    let url = std::env::var("FERRETLINK_URL").expect("FERRETLINK_URL");
    let token = std::env::var("FERRETLINK_TOKEN").expect("FERRETLINK_TOKEN");
    let a: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize| a.get(i).cloned().unwrap_or_default();
    let mut ws = ferretlink_client::connect_with(
        &url.replace("/tech/ws", "/tech/tunnel"),
        &token,
        &[
            (HDR_DEVICE, arg(0)),
            (HDR_PORT, ferretlink_proto::FILES_PORT.to_string()),
        ],
    )
    .await
    .expect("connect");
    let send = |r: Request| Message::Binary(serde_json::to_vec(&r).unwrap());
    match arg(1).as_str() {
        "list" => {
            ws.send(send(Request::List { path: arg(2) })).await.unwrap();
            reply(&mut ws).await;
        }
        "get" => {
            ws.send(send(Request::Get { path: arg(2) })).await.unwrap();
            let head = reply(&mut ws).await;
            let mut data = Vec::new();
            while (data.len() as u64) < head.size {
                data.extend(next(&mut ws).await);
            }
            std::fs::write(arg(3), &data).unwrap();
            println!("got {} bytes", data.len());
        }
        "put" => {
            let data = std::fs::read(arg(4)).unwrap();
            ws.send(send(Request::Put {
                dir: arg(2),
                name: arg(3),
                size: data.len() as u64,
                overwrite: arg(5) == "overwrite",
            }))
            .await
            .unwrap();
            if reply(&mut ws).await.error.is_some() {
                return;
            }
            for c in data.chunks(CHUNK) {
                ws.send(Message::Binary(c.to_vec())).await.unwrap();
            }
            reply(&mut ws).await;
        }
        "mkdir" => {
            ws.send(send(Request::Mkdir {
                dir: arg(2),
                name: arg(3),
            }))
            .await
            .unwrap();
            reply(&mut ws).await;
        }
        "delete" => {
            ws.send(send(Request::Delete { path: arg(2) }))
                .await
                .unwrap();
            reply(&mut ws).await;
        }
        "rename" => {
            ws.send(send(Request::Rename {
                path: arg(2),
                name: arg(3),
            }))
            .await
            .unwrap();
            reply(&mut ws).await;
        }
        op => eprintln!("unknown op {op}"),
    }
    let _ = ws.close(None).await;
}
