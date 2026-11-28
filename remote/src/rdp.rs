//! RDP client (IronRDP). The session (TLS + CredSSP/NLA) is end to end between
//! the technician and the endpoint; the FerretLink server only relays bytes.

use std::io;
use std::net::TcpStream;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ironrdp::connector::{self, ClientConnector, ConnectionResult, Credentials};
use ironrdp::graphics::image_processing::PixelFormat;
use ironrdp::input::{Database, MouseButton, MousePosition, Operation, Scancode, WheelRotations};
use ironrdp::pdu::gcc::KeyboardType;
use ironrdp::pdu::geometry::InclusiveRectangle;
use ironrdp::pdu::rdp::capability_sets::MajorPlatformType;
use ironrdp::pdu::rdp::client_info::{PerformanceFlags, TimezoneInfo};
use ironrdp::session::image::DecodedImage;
use ironrdp::session::{ActiveStage, ActiveStageBuilder, ActiveStageOutput};

use crate::{Event, Input, Params};

type Tls = rustls::StreamOwned<rustls::ClientConnection, TcpStream>;
type Framed = ironrdp_blocking::Framed<Tls>;

/// Run a session until it ends. Returns `Ok` on a normal disconnect.
pub fn run(
    params: Params,
    inputs: Receiver<Input>,
    mut on_event: impl FnMut(Event),
) -> Result<(), String> {
    let (result, mut framed) = connect(&params).map_err(|e| format!("Couldn't connect: {e}"))?;

    let width = result.desktop_size.width;
    let height = result.desktop_size.height;
    let mut image = DecodedImage::new(PixelFormat::RgbA32, width, height);
    on_event(Event::Connected { width, height });

    let mut stage = ActiveStageBuilder {
        static_channels: result.static_channels,
        user_channel_id: result.user_channel_id,
        io_channel_id: result.io_channel_id,
        message_channel_id: result.message_channel_id,
        share_id: result.share_id,
        compression_type: result.compression_type,
        enable_server_pointer: result.enable_server_pointer,
        pointer_software_rendering: result.pointer_software_rendering,
    }
    .build();

    // Short read timeout so input is handled promptly between server frames.
    framed
        .get_inner_mut()
        .0
        .sock
        .set_read_timeout(Some(Duration::from_millis(8)))
        .map_err(|e| e.to_string())?;

    let mut db = Database::new();
    let mut dirty: Option<InclusiveRectangle> = None;
    let mut last_flush = Instant::now();
    let frame_interval = Duration::from_millis(33);

    loop {
        // 1. Input from the window.
        loop {
            let input = match inputs.try_recv() {
                Ok(i) => i,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return disconnect(&mut stage, &mut framed),
            };
            let events = match input {
                Input::Disconnect => return disconnect(&mut stage, &mut framed),
                Input::ReleaseAll => db.release_all(),
                other => db.apply(to_operations(other)),
            };
            let outputs = stage
                .process_fastpath_input(&mut image, &events)
                .map_err(|e| format!("input: {e}"))?;
            if handle(outputs, &mut framed, &mut dirty)? {
                return Ok(());
            }
        }

        // 2. Frames from the server.
        match framed.read_pdu() {
            Ok((action, payload)) => {
                let outputs = stage
                    .process(&mut image, action, &payload)
                    .map_err(|e| format!("session: {e}"))?;
                if handle(outputs, &mut framed, &mut dirty)? {
                    return Ok(());
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                return Err("The remote session ended.".into())
            }
            Err(e) => return Err(format!("connection lost: {e}")),
        }

        // 3. Repaint at most ~30 times a second.
        if last_flush.elapsed() >= frame_interval {
            if let Some(r) = dirty.take() {
                on_event(extract(&image, &r));
            }
            last_flush = Instant::now();
        }
    }
}

fn disconnect(stage: &mut ActiveStage, framed: &mut Framed) -> Result<(), String> {
    if let Ok(outputs) = stage.graceful_shutdown() {
        for o in outputs {
            if let ActiveStageOutput::ResponseFrame(f) = o {
                let _ = framed.write_all(&f);
            }
        }
    }
    Ok(())
}

/// Returns true when the server ended the session.
fn handle(
    outputs: Vec<ActiveStageOutput>,
    framed: &mut Framed,
    dirty: &mut Option<InclusiveRectangle>,
) -> Result<bool, String> {
    for out in outputs {
        match out {
            ActiveStageOutput::ResponseFrame(frame) => framed
                .write_all(&frame)
                .map_err(|e| format!("write: {e}"))?,
            ActiveStageOutput::GraphicsUpdate(r) => {
                *dirty = Some(match dirty.take() {
                    None => r,
                    Some(d) => InclusiveRectangle {
                        left: d.left.min(r.left),
                        top: d.top.min(r.top),
                        right: d.right.max(r.right),
                        bottom: d.bottom.max(r.bottom),
                    },
                });
            }
            ActiveStageOutput::Terminate(_) => return Ok(true),
            ActiveStageOutput::DeactivateAll => {
                return Err(
                    "The remote computer reset the session (reactivation isn't supported yet)."
                        .into(),
                )
            }
            _ => {}
        }
    }
    Ok(false)
}

fn extract(image: &DecodedImage, r: &InclusiveRectangle) -> Event {
    let right = r.right.min(image.width().saturating_sub(1));
    let bottom = r.bottom.min(image.height().saturating_sub(1));
    let (x, y) = (r.left.min(right), r.top.min(bottom));
    let (w, h) = (right - x + 1, bottom - y + 1);
    let stride = image.stride();
    let data = image.data();
    let mut rgba = Vec::with_capacity(usize::from(w) * usize::from(h) * 4);
    for row in y..=bottom {
        let start = usize::from(row) * stride + usize::from(x) * 4;
        rgba.extend_from_slice(&data[start..start + usize::from(w) * 4]);
    }
    // The canvas expects opaque pixels.
    for px in rgba.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    Event::Frame { x, y, w, h, rgba }
}

fn to_operations(input: Input) -> Vec<Operation> {
    match input {
        Input::MouseMove { x, y } => vec![Operation::MouseMove(MousePosition { x, y })],
        Input::MouseButton { button, down } => match MouseButton::from_web_button(button) {
            Some(b) if down => vec![Operation::MouseButtonPressed(b)],
            Some(b) => vec![Operation::MouseButtonReleased(b)],
            None => vec![],
        },
        Input::Wheel { vertical, units } => vec![Operation::WheelRotations(WheelRotations {
            is_vertical: vertical,
            rotation_units: units,
        })],
        Input::Key { scancode, down, .. } => {
            let sc = Scancode::from_u16(scancode);
            vec![if down {
                Operation::KeyPressed(sc)
            } else {
                Operation::KeyReleased(sc)
            }]
        }
        Input::ReleaseAll | Input::Disconnect => vec![],
    }
}

fn connect(p: &Params) -> Result<(ConnectionResult, Framed), Box<dyn std::error::Error>> {
    let tcp = TcpStream::connect(("127.0.0.1", p.local_port))?;
    tcp.set_nodelay(true)?;
    let client_addr = tcp.local_addr()?;
    let mut framed = ironrdp_blocking::Framed::new(tcp);
    let mut connector = ClientConnector::new(config(p), client_addr);

    let should_upgrade = ironrdp_blocking::connect_begin(&mut framed, &mut connector)?;
    let (tls, server_public_key) = tls_upgrade(framed.into_inner_no_leftover())?;
    let upgraded = ironrdp_blocking::mark_as_upgraded(should_upgrade, &mut connector);
    let mut framed = ironrdp_blocking::Framed::new(tls);

    let result = ironrdp_blocking::connect_finalize(
        upgraded,
        connector,
        &mut framed,
        &mut NoNetwork,
        "ferretlink-target".into(),
        server_public_key,
        None,
    )?;
    Ok((result, framed))
}

fn config(p: &Params) -> connector::Config {
    connector::Config {
        credentials: Credentials::UsernamePassword {
            username: p.username.clone(),
            password: p.password.clone(),
        },
        domain: p.domain.clone(),
        enable_tls: false,
        enable_credssp: true,
        keyboard_type: KeyboardType::IbmEnhanced,
        keyboard_subtype: 0,
        keyboard_layout: 0,
        keyboard_functional_keys_count: 12,
        ime_file_name: String::new(),
        dig_product_id: String::new(),
        desktop_size: connector::DesktopSize {
            width: p.width,
            height: p.height,
        },
        bitmap: None,
        client_build: 0,
        client_name: "FerretLink".to_owned(),
        client_dir: "C:\\Windows\\System32\\mstscax.dll".to_owned(),
        #[cfg(windows)]
        platform: MajorPlatformType::WINDOWS,
        #[cfg(target_os = "macos")]
        platform: MajorPlatformType::MACINTOSH,
        #[cfg(not(any(windows, target_os = "macos")))]
        platform: MajorPlatformType::UNIX,
        // Draw the pointer into the framebuffer so the technician sees it.
        enable_server_pointer: true,
        pointer_software_rendering: true,
        request_data: None,
        autologon: false,
        enable_audio_playback: false,
        compression_type: None,
        multitransport_flags: None,
        performance_flags: PerformanceFlags::default(),
        desktop_scale_factor: 0,
        hardware_id: None,
        license_cache: None,
        timezone_info: TimezoneInfo::default(),
        alternate_shell: String::new(),
        work_dir: String::new(),
    }
}

/// CredSSP with a local or NTLM account needs no extra network access; Kerberos
/// (KDC lookups) isn't supported yet.
struct NoNetwork;

impl sspi::network_client::NetworkClient for NoNetwork {
    fn send(&self, _request: &sspi::NetworkRequest) -> sspi::Result<Vec<u8>> {
        Err(sspi::Error::new(
            sspi::ErrorKind::NoAuthenticatingAuthority,
            "Kerberos isn't supported; use a local or NTLM account",
        ))
    }
}

fn tls_upgrade(tcp: TcpStream) -> Result<(Tls, Vec<u8>), Box<dyn std::error::Error>> {
    use std::io::Write as _;
    // RDP servers normally present self-signed certificates. Identity is bound
    // by CredSSP, which checks the server's public key against the NTLM exchange.
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(danger::AcceptAny))
        .with_no_client_auth();
    // CredSSP doesn't support TLS session resumption.
    cfg.resumption = rustls::client::Resumption::disabled();

    let name = rustls::pki_types::ServerName::try_from("127.0.0.1")?.to_owned();
    let conn = rustls::ClientConnection::new(Arc::new(cfg), name)?;
    let mut tls = rustls::StreamOwned::new(conn, tcp);
    tls.flush()?;
    let cert = tls
        .conn
        .peer_certificates()
        .and_then(|c| c.first())
        .ok_or("server sent no certificate")?;
    let key = public_key(cert)?;
    Ok((tls, key))
}

fn public_key(cert: &[u8]) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    use x509_cert::der::Decode as _;
    let cert = x509_cert::Certificate::from_der(cert)?;
    Ok(cert
        .tbs_certificate
        .subject_public_key_info
        .subject_public_key
        .as_bytes()
        .ok_or("certificate public key is not byte-aligned")?
        .to_owned())
}

mod danger {
    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::{pki_types, DigitallySignedStruct, Error, SignatureScheme};

    #[derive(Debug)]
    pub(super) struct AcceptAny;

    impl ServerCertVerifier for AcceptAny {
        fn verify_server_cert(
            &self,
            _: &pki_types::CertificateDer<'_>,
            _: &[pki_types::CertificateDer<'_>],
            _: &pki_types::ServerName<'_>,
            _: &[u8],
            _: pki_types::UnixTime,
        ) -> Result<ServerCertVerified, Error> {
            Ok(ServerCertVerified::assertion())
        }
        fn verify_tls12_signature(
            &self,
            _: &[u8],
            _: &pki_types::CertificateDer<'_>,
            _: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            Ok(HandshakeSignatureValid::assertion())
        }
        fn verify_tls13_signature(
            &self,
            _: &[u8],
            _: &pki_types::CertificateDer<'_>,
            _: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            Ok(HandshakeSignatureValid::assertion())
        }
        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            rustls::crypto::ring::default_provider()
                .signature_verification_algorithms
                .supported_schemes()
        }
    }
}
