//! Screen capture on macOS with ScreenCaptureKit.
//!
//! A stream per display hands over NV12 pixel buffers (what the encoder
//! wants, so no conversion) only when the screen changes, with the pointer
//! drawn in. FerretLink's own windows (chat, banner) are left out of the
//! picture. Needs the Screen Recording permission.

use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::time::Duration;

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use ferretlink_native::msg::Screen;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{define_class, msg_send, AllocAnyThread, DefinedClass};
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::{
    CGDirectDisplayID, CGDisplayBounds, CGDisplayCopyDisplayMode, CGDisplayIsMain,
    CGDisplayMode, CGGetActiveDisplayList,
    CGPreflightScreenCaptureAccess,
};
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_core_video::{
    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, CVPixelBuffer, CVPixelBufferGetHeight,
    CVPixelBufferGetWidth,
};
use objc2_foundation::{NSArray, NSError, NSObject, NSObjectProtocol};
use objc2_screen_capture_kit::{
    SCContentFilter, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamOutput,
    SCStreamOutputType,
};

/// Longest edge sent (pixels). Bigger Retina panels are scaled down to this.
const MAX_EDGE: usize = 2560;

/// A display: its id and where it sits (points for position and input,
/// pixels for the picture).
#[derive(Clone, PartialEq)]
pub struct Display {
    pub id: CGDirectDisplayID,
    pub screen: Screen,
    /// Size in points (what input coordinates use).
    pub points: (u32, u32),
}

/// The active displays, main first then left to right.
pub fn displays() -> Vec<Display> {
    let mut ids = [0u32; 16];
    let mut n = 0u32;
    let _ = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut n) };
    let mut list: Vec<Display> = ids[..n as usize]
        .iter()
        .map(|&id| {
            let b = CGDisplayBounds(id);
            let mode = CGDisplayCopyDisplayMode(id);
            let (pw, ph) = (
                CGDisplayMode::pixel_width(mode.as_deref()),
                CGDisplayMode::pixel_height(mode.as_deref()),
            );
            let (w, h) = (b.size.width.max(1.0) as u32, b.size.height.max(1.0) as u32);
            Display {
                id,
                screen: Screen {
                    x: b.origin.x as i32,
                    y: b.origin.y as i32,
                    w: if pw > 0 { pw as u32 } else { w },
                    h: if ph > 0 { ph as u32 } else { h },
                    primary: CGDisplayIsMain(id),
                },
                points: (w, h),
            }
        })
        .collect();
    list.sort_by_key(|d| (!d.screen.primary, d.screen.x, d.screen.y));
    list
}

/// Whether this process may record the screen (without asking).
pub fn allowed() -> bool {
    CGPreflightScreenCaptureAccess()
}

/// One captured picture.
pub struct Frame(pub CFRetained<CVPixelBuffer>);
// Pixel buffers are reference counted and safe to hand between threads.
unsafe impl Send for Frame {}

impl Frame {
    pub fn size(&self) -> (usize, usize) {
        (CVPixelBufferGetWidth(&self.0), CVPixelBufferGetHeight(&self.0))
    }
}

pub struct OutputIvars {
    tx: SyncSender<Frame>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "FerretLinkStreamOutput"]
    #[ivars = OutputIvars]
    struct StreamOutput;

    unsafe impl NSObjectProtocol for StreamOutput {}

    unsafe impl SCStreamOutput for StreamOutput {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn did_output(&self, _stream: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
            if kind != SCStreamOutputType::Screen {
                return;
            }
            // Frames that only say "nothing changed" carry no picture.
            let Some(pb) = (unsafe { sample.image_buffer() }) else {
                return;
            };
            // Full: the video side is behind, and a newer frame will follow.
            match self.ivars().tx.try_send(Frame(pb)) {
                Ok(()) | Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {}
            }
        }
    }
);

impl StreamOutput {
    fn new(tx: SyncSender<Frame>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(OutputIvars { tx });
        unsafe { msg_send![super(this), init] }
    }
}

struct Sendable<T>(T);
unsafe impl<T> Send for Sendable<T> {}

fn error_text(e: *mut NSError) -> String {
    if e.is_null() {
        return "unknown error".into();
    }
    unsafe { (*e).localizedDescription() }.to_string()
}

fn shareable_content() -> Result<Retained<SCShareableContent>, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let block = RcBlock::new(move |content: *mut SCShareableContent, err: *mut NSError| {
        let r = match unsafe { Retained::retain(content) } {
            Some(c) => Ok(Sendable(c)),
            None => Err(error_text(err)),
        };
        let _ = tx.send(r);
    });
    unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&block) };
    match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(c)) => Ok(c.0),
        Ok(Err(e)) => Err(format!("can't see the screen: {e}")),
        Err(_) => Err("the screen didn't answer".into()),
    }
}

/// A running capture of one display. Stops when dropped.
pub struct Capture {
    stream: Retained<SCStream>,
    _output: Retained<StreamOutput>,
    _queue: DispatchRetained<DispatchQueue>,
    pub frames: Receiver<Frame>,
    /// Picture size in pixels.
    pub size: (usize, usize),
}

impl Capture {
    pub fn start(display: &Display, fps: u32) -> Result<Self, String> {
        if !allowed() {
            // Shows macOS's own prompt (once) so the user can turn it on.
            let _ = objc2_core_graphics::CGRequestScreenCaptureAccess();
            return Err("FerretLink needs the Screen Recording permission on this Mac (System Settings > Privacy & Security > Screen & System Audio Recording)".into());
        }
        let content = shareable_content()?;
        let sc_display = unsafe { content.displays() }
            .iter()
            .find(|d| unsafe { d.displayID() } == display.id)
            .ok_or("that display isn't there any more")?;
        // Leave FerretLink's own windows (chat, session banner) out.
        let me = std::process::id() as i32;
        let own: Vec<_> = unsafe { content.applications() }
            .iter()
            .filter(|a| unsafe { a.processID() } == me)
            .collect();
        let filter = unsafe {
            SCContentFilter::initWithDisplay_excludingApplications_exceptingWindows(
                SCContentFilter::alloc(),
                &sc_display,
                &NSArray::from_retained_slice(&own),
                &NSArray::new(),
            )
        };

        let (mut w, mut h) = (display.screen.w as usize, display.screen.h as usize);
        let long = w.max(h);
        if long > MAX_EDGE {
            w = w * MAX_EDGE / long;
            h = h * MAX_EDGE / long;
        }
        let (w, h) = (w & !1, h & !1);
        let config = unsafe { SCStreamConfiguration::new() };
        unsafe {
            config.setWidth(w);
            config.setHeight(h);
            config.setPixelFormat(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange);
            config.setMinimumFrameInterval(CMTime::new(1, fps as i32));
            config.setShowsCursor(true);
            config.setColorMatrix(objc2_core_graphics::kCGDisplayStreamYCbCrMatrix_ITU_R_709_2);
            config.setQueueDepth(5);
        }

        let (tx, frames) = sync_channel::<Frame>(2);
        let output = StreamOutput::new(tx);
        let queue = DispatchQueue::new("app.ferretlink.capture", None);
        let stream = unsafe {
            SCStream::initWithFilter_configuration_delegate(SCStream::alloc(), &filter, &config, None)
        };
        unsafe {
            stream.addStreamOutput_type_sampleHandlerQueue_error(
                ProtocolObject::from_ref(&*output),
                SCStreamOutputType::Screen,
                Some(&queue),
            )
        }
        .map_err(|e| format!("can't capture the screen: {}", e.localizedDescription()))?;

        let (stx, srx) = std::sync::mpsc::channel();
        let done = RcBlock::new(move |err: *mut NSError| {
            let _ = stx.send(if err.is_null() { Ok(()) } else { Err(error_text(err)) });
        });
        unsafe { stream.startCaptureWithCompletionHandler(Some(&done)) };
        match srx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(format!("can't capture the screen: {e}")),
            Err(_) => return Err("screen capture didn't start".into()),
        }
        Ok(Self {
            stream,
            _output: output,
            _queue: queue,
            frames,
            size: (w, h),
        })
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        unsafe { self.stream.stopCaptureWithCompletionHandler(None) };
    }
}
