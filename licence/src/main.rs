//! `ferretlink-licence`: the tool Ferret Link uses to make signing keys,
//! licences and update manifests. It needs a private key file, which never
//! goes in this repository. Customers don't need it.
//!
//!   ferretlink-licence keygen KEYFILE            (prints the public key bytes, not the private key)
//!   ferretlink-licence sign KEYFILE --id FL-2026-0001 --customer NAME [--console HOST]
//!       --model technician|session --seats N [--custom-build] --days N
//!   ferretlink-licence check LICENCE_FILE [--console URL]
//!   ferretlink-licence manifest KEYFILE --version V [--notes TEXT] [--channel stable]
//!       --artifact PLATFORM:KIND:URL:FILE ...   (FILE is read for its size and SHA-256)
//!   ferretlink-licence verify-manifest FILE

use ferretlink_licence::*;
use std::process::exit;

fn die(msg: impl std::fmt::Display) -> ! {
    eprintln!("{msg}");
    exit(1)
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let one = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1).cloned())
    };
    let all = |name: &str| -> Vec<String> {
        args.iter()
            .enumerate()
            .filter(|(_, a)| *a == name)
            .filter_map(|(i, _)| args.get(i + 1).cloned())
            .collect()
    };
    let need = |name: &str| one(name).unwrap_or_else(|| die(format!("missing {name}")));
    let key = |i: usize| {
        let path = args.get(i).unwrap_or_else(|| die("missing KEYFILE"));
        let text = std::fs::read_to_string(path).unwrap_or_else(|e| die(format!("{path}: {e}")));
        signing_key_from_file(&text).unwrap_or_else(|e| die(e))
    };
    match args.first().map(String::as_str) {
        Some("keygen") => {
            use std::os::unix::fs::OpenOptionsExt;
            use std::io::Write;
            let path = args.get(1).unwrap_or_else(|| die("missing KEYFILE"));
            let (private, public) = generate_key();
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)
                .unwrap_or_else(|e| die(format!("{path}: {e}")));
            f.write_all(private.as_bytes()).unwrap_or_else(|e| die(e));
            println!("Private key written to {path} (keep it secret and backed up).");
            println!("Public key, for licence/src/keys.rs:");
            println!(
                "[{}]",
                public.iter().map(|b| format!("0x{b:02x}")).collect::<Vec<_>>().join(", ")
            );
        }
        Some("sign") => {
            let k = key(1);
            let model = match need("--model").as_str() {
                "technician" => Model::Technician,
                "session" => Model::Session,
                _ => die("--model is technician or session"),
            };
            let days: i64 = need("--days").parse().unwrap_or_else(|_| die("--days is a number"));
            let l = Licence {
                v: 1,
                id: need("--id"),
                customer: need("--customer"),
                console: one("--console").unwrap_or_default(),
                model,
                seats: need("--seats").parse().unwrap_or_else(|_| die("--seats is a number")),
                custom_build: args.iter().any(|a| a == "--custom-build"),
                issued: now(),
                expires: now() + days * 86400,
            };
            println!("{}", sign(&l, &k));
        }
        Some("check") => {
            let path = args.get(1).unwrap_or_else(|| die("missing LICENCE_FILE"));
            let text = std::fs::read_to_string(path).unwrap_or_else(|e| die(format!("{path}: {e}")));
            let s = status(Some(&text), one("--console").as_deref(), now());
            println!("{}", serde_json::to_string_pretty(&s).unwrap());
            if !s.state.paid() {
                exit(1);
            }
        }
        Some("manifest") => {
            let k = key(1);
            let mut artifacts = vec![];
            for a in all("--artifact") {
                let parts: Vec<&str> = a.splitn(4, ':').collect();
                let [platform, kind, rest @ ..] = parts.as_slice() else {
                    die("--artifact PLATFORM:KIND:URL:FILE");
                };
                // The URL contains colons, so FILE is after the last one.
                let rest = rest.join(":");
                let (url, file) = rest.rsplit_once(':').unwrap_or_else(|| die("--artifact PLATFORM:KIND:URL:FILE"));
                let bytes = std::fs::read(file).unwrap_or_else(|e| die(format!("{file}: {e}")));
                artifacts.push(Artifact {
                    platform: (*platform).into(),
                    kind: (*kind).into(),
                    url: url.into(),
                    sha256: sha256_hex(&bytes),
                    size: bytes.len() as u64,
                });
            }
            let m = Manifest {
                v: 1,
                channel: one("--channel").unwrap_or_else(|| "stable".into()),
                version: need("--version"),
                released: now(),
                notes: one("--notes").unwrap_or_default(),
                artifacts,
            };
            println!("{}", sign_manifest(&m, &k));
        }
        Some("verify-manifest") => {
            let path = args.get(1).unwrap_or_else(|| die("missing FILE"));
            let text = std::fs::read_to_string(path).unwrap_or_else(|e| die(format!("{path}: {e}")));
            match parse_manifest(&text) {
                Ok(m) => println!("{}", serde_json::to_string_pretty(&m).unwrap()),
                Err(e) => die(e),
            }
        }
        _ => die("usage: ferretlink-licence keygen|sign|check|manifest|verify-manifest (see the file header)"),
    }
}
