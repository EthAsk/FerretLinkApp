//! Test helper: `vncprobe <local_port>` with the password in FERRETLINK_VNC_PASSWORD.
//! Set FERRETLINK_PROBE_PPM=path to save the final picture.
use std::sync::{Arc, Mutex};

fn main() {
    let port: u16 = std::env::args()
        .nth(1)
        .and_then(|p| p.parse().ok())
        .expect("port");
    let password = std::env::var("FERRETLINK_VNC_PASSWORD").unwrap_or_default();
    let ppm = std::env::var("FERRETLINK_PROBE_PPM").ok();
    let (tx, rx) = std::sync::mpsc::channel();
    let params = ferretlink_remote::Params {
        local_port: port,
        username: String::new(),
        password,
        domain: None,
        width: 0,
        height: 0,
    };
    // (width, height, rgb)
    let fb = Arc::new(Mutex::new((0usize, 0usize, Vec::<u8>::new())));
    let fb2 = fb.clone();
    let t = std::thread::spawn(move || {
        let mut frames = 0usize;
        ferretlink_remote::vnc::run(params, rx, move |ev| match ev {
            ferretlink_remote::Event::Connected { width, height } => {
                println!("connected {width}x{height}");
                let (w, h) = (usize::from(width), usize::from(height));
                *fb2.lock().unwrap() = (w, h, vec![0; w * h * 3]);
            }
            ferretlink_remote::Event::Frame { x, y, w, h, rgba } => {
                frames += 1;
                println!("frame {frames}: {w}x{h}");
                let mut g = fb2.lock().unwrap();
                let (fw, fh) = (g.0, g.1);
                for row in 0..usize::from(h) {
                    for col in 0..usize::from(w) {
                        let (fx, fy) = (usize::from(x) + col, usize::from(y) + row);
                        if fx < fw && fy < fh {
                            let s = (row * usize::from(w) + col) * 4;
                            let d = (fy * fw + fx) * 3;
                            g.2[d..d + 3].copy_from_slice(&rgba[s..s + 3]);
                        }
                    }
                }
            }
        })
    });
    // Optional: FERRETLINK_PROBE_TYPE=text clicks the middle and types text + Enter.
    if let Ok(text) = std::env::var("FERRETLINK_PROBE_TYPE") {
        use ferretlink_remote::Input;
        std::thread::sleep(std::time::Duration::from_secs(3));
        let (w, h) = {
            let g = fb.lock().unwrap();
            (g.0 as u16, g.1 as u16)
        };
        let _ = tx.send(Input::MouseMove { x: w / 2, y: h / 2 });
        let _ = tx.send(Input::MouseButton {
            button: 0,
            down: true,
        });
        let _ = tx.send(Input::MouseButton {
            button: 0,
            down: false,
        });
        std::thread::sleep(std::time::Duration::from_millis(300));
        let keys = text.chars().map(|c| c as u32).chain(Some(0xff0d));
        for k in keys {
            for down in [true, false] {
                let _ = tx.send(Input::Key {
                    scancode: 0,
                    keysym: k,
                    down,
                });
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        std::thread::sleep(std::time::Duration::from_secs(3));
    }
    // Optional: FERRETLINK_PROBE_CAD=1 presses Ctrl+Alt+Del after 3 seconds.
    if std::env::var("FERRETLINK_PROBE_CAD").is_ok() {
        use ferretlink_remote::Input;
        std::thread::sleep(std::time::Duration::from_secs(3));
        for (k, down) in [
            (0xffe3, true),
            (0xffe9, true),
            (0xffff, true),
            (0xffff, false),
            (0xffe9, false),
            (0xffe3, false),
        ] {
            let _ = tx.send(Input::Key {
                scancode: 0,
                keysym: k,
                down,
            });
        }
    }
    std::thread::sleep(std::time::Duration::from_secs(6));
    let _ = tx.send(ferretlink_remote::Input::Disconnect);
    println!("result: {:?}", t.join().unwrap());
    if let Some(path) = ppm {
        let g = fb.lock().unwrap();
        let mut out = format!("P6 {} {} 255\n", g.0, g.1).into_bytes();
        out.extend_from_slice(&g.2);
        let _ = std::fs::write(path, out);
    }
}
