//! H.264 encoding on macOS with VideoToolbox (the hardware encoder where
//! there is one). Takes the NV12 pixel buffers ScreenCaptureKit hands over
//! and produces Annex B (start codes, SPS/PPS before every key frame), which
//! is what the app's WebCodecs decoder is given on every platform.

use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::Mutex;

use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_media::{
    kCMVideoCodecType_H264, CMFormatDescription, CMSampleBuffer, CMTime,
    CMVideoFormatDescriptionGetH264ParameterSetAtIndex,
};
use objc2_core_video::CVPixelBuffer;
use objc2_video_toolbox::{
    kVTCompressionPropertyKey_AllowFrameReordering, kVTCompressionPropertyKey_AverageBitRate,
    kVTCompressionPropertyKey_ExpectedFrameRate, kVTCompressionPropertyKey_MaxFrameDelayCount,
    kVTCompressionPropertyKey_MaxKeyFrameInterval, kVTCompressionPropertyKey_ProfileLevel,
    kVTCompressionPropertyKey_RealTime, kVTEncodeFrameOptionKey_ForceKeyFrame,
    kVTProfileLevel_H264_ConstrainedBaseline_AutoLevel,
    kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder, VTCompressionSession,
    VTEncodeInfoFlags, VTSession, VTSessionSetProperty,
};

/// Encoded output collected by the callback (one encode call, one frame).
struct Sink {
    out: Mutex<Vec<u8>>,
}

pub struct Encoder {
    session: CFRetained<VTCompressionSession>,
    sink: Box<Sink>,
    pub w: u32,
    pub h: u32,
}

// The session is only used from the video thread; VideoToolbox itself is
// thread safe.
unsafe impl Send for Encoder {}

const START: [u8; 4] = [0, 0, 0, 1];

unsafe extern "C-unwind" fn on_output(
    refcon: *mut c_void,
    _frame: *mut c_void,
    status: i32,
    _flags: VTEncodeInfoFlags,
    sample: *mut CMSampleBuffer,
) {
    if status != 0 || refcon.is_null() || sample.is_null() {
        return;
    }
    let sink = unsafe { &*(refcon as *const Sink) };
    let sample = unsafe { &*sample };
    let mut out = Vec::new();
    unsafe {
        // Every key frame carries the parameter sets, so a decoder can start there.
        let key = !not_sync(sample);
        if key {
            if let Some(fd) = sample.format_description() {
                append_parameter_sets(&fd, &mut out);
            }
        }
        let Some(block) = sample.data_buffer() else { return };
        let len = block.data_length();
        let mut avcc = vec![0u8; len];
        if len == 0
            || block.copy_data_bytes(0, len, NonNull::new_unchecked(avcc.as_mut_ptr().cast())) != 0
        {
            return;
        }
        // AVCC (4-byte big-endian lengths) to Annex B.
        let mut i = 0;
        while i + 4 <= avcc.len() {
            let n = u32::from_be_bytes([avcc[i], avcc[i + 1], avcc[i + 2], avcc[i + 3]]) as usize;
            i += 4;
            if i + n > avcc.len() {
                break;
            }
            out.extend_from_slice(&START);
            out.extend_from_slice(&avcc[i..i + n]);
            i += n;
        }
    }
    sink.out.lock().unwrap().extend_from_slice(&out);
}

/// The sample isn't a sync (key) frame.
unsafe fn not_sync(sample: &CMSampleBuffer) -> bool {
    use objc2_core_foundation::{CFArray, CFDictionary as Dict};
    use objc2_core_media::kCMSampleAttachmentKey_NotSync;
    let Some(arr) = (unsafe { sample.sample_attachments_array(false) }) else {
        return false;
    };
    let arr: &CFArray = &arr;
    if arr.count() == 0 {
        return false;
    }
    let first = unsafe { arr.value_at_index(0) } as *const Dict;
    if first.is_null() {
        return false;
    }
    let dict = unsafe { &*first };
    let key: &CFString = unsafe { kCMSampleAttachmentKey_NotSync };
    unsafe { dict.value(key as *const CFString as *const c_void) }
        .cast::<CFBoolean>()
        .as_ref()
        .is_some_and(|b| b.as_bool())
}

unsafe fn append_parameter_sets(fd: &CMFormatDescription, out: &mut Vec<u8>) {
    let mut count = 0usize;
    let mut i = 0usize;
    loop {
        let mut p: *const u8 = ptr::null();
        let mut size = 0usize;
        let st = unsafe {
            CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                fd,
                i,
                &mut p,
                &mut size,
                &mut count,
                ptr::null_mut(),
            )
        };
        if st != 0 || p.is_null() {
            break;
        }
        out.extend_from_slice(&START);
        out.extend_from_slice(unsafe { std::slice::from_raw_parts(p, size) });
        i += 1;
        if i >= count {
            break;
        }
    }
}

fn set(session: &VTCompressionSession, key: &CFString, value: &CFType) {
    let s: &VTSession = session.as_ref();
    let _ = unsafe { VTSessionSetProperty(s, key, Some(value)) };
}

impl Encoder {
    pub fn new(w: u32, h: u32, fps: u32, bitrate: u32) -> Result<Self, String> {
        let sink = Box::new(Sink {
            out: Mutex::new(Vec::new()),
        });
        let spec = CFDictionary::<CFString, CFType>::from_slices(
            &[unsafe { kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder }],
            &[CFBoolean::new(true).as_ref()],
        );
        let mut raw: *mut VTCompressionSession = ptr::null_mut();
        let st = unsafe {
            VTCompressionSession::create(
                None,
                w as i32,
                h as i32,
                kCMVideoCodecType_H264,
                Some(spec.as_opaque()),
                None,
                None,
                Some(on_output),
                &*sink as *const Sink as *mut c_void,
                NonNull::from(&mut raw),
            )
        };
        if st != 0 || raw.is_null() {
            return Err(format!("can't start the video encoder ({st})"));
        }
        let session = unsafe { CFRetained::from_raw(NonNull::new_unchecked(raw)) };
        unsafe {
            set(&session, kVTCompressionPropertyKey_RealTime, CFBoolean::new(true).as_ref());
            set(
                &session,
                kVTCompressionPropertyKey_ProfileLevel,
                kVTProfileLevel_H264_ConstrainedBaseline_AutoLevel.as_ref(),
            );
            set(&session, kVTCompressionPropertyKey_AllowFrameReordering, CFBoolean::new(false).as_ref());
            set(&session, kVTCompressionPropertyKey_MaxFrameDelayCount, CFNumber::new_i32(0).as_ref());
            // Key frames when asked for (start, new viewer, catching up) and
            // otherwise rarely: screen content compresses far better without.
            set(&session, kVTCompressionPropertyKey_MaxKeyFrameInterval, CFNumber::new_i32(fps as i32 * 60).as_ref());
            set(&session, kVTCompressionPropertyKey_AverageBitRate, CFNumber::new_i32(bitrate as i32).as_ref());
            set(&session, kVTCompressionPropertyKey_ExpectedFrameRate, CFNumber::new_i32(fps as i32).as_ref());
            // Say what the colours are (capture uses BT.709), so every decoder agrees.
            use objc2_core_video::{
                kCVImageBufferColorPrimaries_ITU_R_709_2, kCVImageBufferTransferFunction_ITU_R_709_2,
                kCVImageBufferYCbCrMatrix_ITU_R_709_2,
            };
            use objc2_video_toolbox::{
                kVTCompressionPropertyKey_ColorPrimaries, kVTCompressionPropertyKey_TransferFunction,
                kVTCompressionPropertyKey_YCbCrMatrix,
            };
            set(&session, kVTCompressionPropertyKey_ColorPrimaries, kCVImageBufferColorPrimaries_ITU_R_709_2.as_ref());
            set(&session, kVTCompressionPropertyKey_TransferFunction, kCVImageBufferTransferFunction_ITU_R_709_2.as_ref());
            set(&session, kVTCompressionPropertyKey_YCbCrMatrix, kCVImageBufferYCbCrMatrix_ITU_R_709_2.as_ref());
        }
        Ok(Self { session, sink, w, h })
    }

    /// Encode one picture; returns its Annex B bytes (empty if the encoder
    /// skipped it).
    pub fn encode(&mut self, pb: &CVPixelBuffer, ts_us: u64, key: bool) -> Result<Vec<u8>, String> {
        let pts = unsafe { CMTime::new(ts_us as i64, 1_000_000) };
        let invalid = unsafe { objc2_core_media::kCMTimeInvalid };
        let props = key.then(|| {
            CFDictionary::<CFString, CFType>::from_slices(
                &[unsafe { kVTEncodeFrameOptionKey_ForceKeyFrame }],
                &[CFBoolean::new(true).as_ref()],
            )
        });
        let st = unsafe {
            self.session.encode_frame(
                pb,
                pts,
                invalid,
                props.as_deref().map(|d| d.as_opaque()),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if st != 0 {
            return Err(format!("video encoding failed ({st})"));
        }
        // Real-time and no reordering: flush so this frame comes out now.
        let _ = unsafe { self.session.complete_frames(pts) };
        Ok(std::mem::take(&mut *self.sink.out.lock().unwrap()))
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.session.complete_frames(objc2_core_media::kCMTimeInvalid);
            self.session.invalidate();
        }
    }
}
