//! H.264 encoding with Windows' own Media Foundation encoder (licensed with
//! Windows; nothing extra to ship). Tuned for screens: low latency, no
//! B-frames, frames only when something changed.

use std::mem::ManuallyDrop;

use windows::core::{Interface, GUID};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::Foundation::VARIANT_BOOL;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};
use windows::Win32::System::Variant::{
    VARENUM, VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_BOOL, VT_UI4,
};

pub struct Encoder {
    mft: IMFTransform,
    codec: Option<ICodecAPI>,
    pub w: u32,
    pub h: u32,
    provides_samples: bool,
    out_size: u32,
    frame_len: u64,
}

fn e(err: windows::core::Error) -> String {
    format!("video encoder: {err}")
}

fn pack(hi: u32, lo: u32) -> u64 {
    (u64::from(hi) << 32) | u64::from(lo)
}

fn variant(vt: VARENUM, val: VARIANT_0_0_0) -> VARIANT {
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: val,
            }),
        },
    }
}

fn set(codec: &ICodecAPI, key: &GUID, v: u32) {
    let v = variant(VT_UI4, VARIANT_0_0_0 { ulVal: v });
    unsafe {
        let _ = codec.SetValue(key, &v);
    }
}

fn set_bool(codec: &ICodecAPI, key: &GUID, on: bool) {
    let v = variant(
        VT_BOOL,
        VARIANT_0_0_0 {
            boolVal: VARIANT_BOOL(if on { -1 } else { 0 }),
        },
    );
    unsafe {
        let _ = codec.SetValue(key, &v);
    }
}

impl Encoder {
    /// `w` and `h` must be even.
    pub fn new(w: u32, h: u32, fps: u32, bitrate: u32) -> Result<Self, String> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).map_err(e)?;
            let input = MFT_REGISTER_TYPE_INFO {
                guidMajorType: MFMediaType_Video,
                guidSubtype: MFVideoFormat_NV12,
            };
            let output = MFT_REGISTER_TYPE_INFO {
                guidMajorType: MFMediaType_Video,
                guidSubtype: MFVideoFormat_H264,
            };
            let mut acts: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut n = 0u32;
            MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER,
                Some(&input),
                Some(&output),
                &mut acts,
                &mut n,
            )
            .map_err(e)?;
            if n == 0 || acts.is_null() {
                return Err("no H.264 encoder on this computer".into());
            }
            let list = std::slice::from_raw_parts_mut(acts, n as usize);
            let mut mft = None;
            for a in list.iter().flatten() {
                if let Ok(t) = a.ActivateObject::<IMFTransform>() {
                    mft = Some(t);
                    break;
                }
            }
            for a in list.iter_mut() {
                drop(a.take());
            }
            CoTaskMemFree(Some(acts as *const _));
            let mft = mft.ok_or("couldn't start the H.264 encoder")?;
            let codec: Option<ICodecAPI> = mft.cast().ok();
            if let Some(c) = &codec {
                set_bool(c, &CODECAPI_AVLowLatencyMode, true);
                set(
                    c,
                    &CODECAPI_AVEncCommonRateControlMode,
                    eAVEncCommonRateControlMode_CBR.0 as u32,
                );
                set(c, &CODECAPI_AVEncCommonMeanBitRate, bitrate);
                set(c, &CODECAPI_AVEncMPVDefaultBPictureCount, 0);
                set(c, &CODECAPI_AVEncMPVGOPSize, fps * 10);
            }

            let out = MFCreateMediaType().map_err(e)?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(e)?;
            out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).map_err(e)?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate).map_err(e)?;
            out.SetUINT64(&MF_MT_FRAME_SIZE, pack(w, h)).map_err(e)?;
            out.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1)).map_err(e)?;
            out.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1)).map_err(e)?;
            out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .map_err(e)?;
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main.0 as u32)
                .map_err(e)?;
            mft.SetOutputType(0, &out, 0).map_err(e)?;

            let inp = MFCreateMediaType().map_err(e)?;
            inp.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(e)?;
            inp.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).map_err(e)?;
            inp.SetUINT64(&MF_MT_FRAME_SIZE, pack(w, h)).map_err(e)?;
            inp.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1)).map_err(e)?;
            inp.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1)).map_err(e)?;
            inp.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .map_err(e)?;
            let _ = inp.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
            let _ = inp.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
            mft.SetInputType(0, &inp, 0).map_err(e)?;

            let info = mft.GetOutputStreamInfo(0).map_err(e)?;
            let provides_samples = info.dwFlags
                & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0)
                as u32
                != 0;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .map_err(e)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .map_err(e)?;
            Ok(Self {
                mft,
                codec,
                w,
                h,
                provides_samples,
                out_size: info.cbSize.max(w * h * 2),
                frame_len: 10_000_000 / u64::from(fps.max(1)),
            })
        }
    }

    /// Encode one NV12 frame. Returns the H.264 it produced (Annex B; may be
    /// empty while the encoder buffers).
    pub fn encode(&mut self, nv12: &[u8], ts_us: u64, key: bool) -> Result<Vec<u8>, String> {
        unsafe {
            if key {
                if let Some(c) = &self.codec {
                    set(c, &CODECAPI_AVEncVideoForceKeyFrame, 1);
                }
            }
            let buf = MFCreateMemoryBuffer(nv12.len() as u32).map_err(e)?;
            let mut p = std::ptr::null_mut();
            buf.Lock(&mut p, None, None).map_err(e)?;
            std::ptr::copy_nonoverlapping(nv12.as_ptr(), p, nv12.len());
            buf.Unlock().map_err(e)?;
            buf.SetCurrentLength(nv12.len() as u32).map_err(e)?;
            let sample = MFCreateSample().map_err(e)?;
            sample.AddBuffer(&buf).map_err(e)?;
            sample.SetSampleTime(ts_us as i64 * 10).map_err(e)?;
            sample.SetSampleDuration(self.frame_len as i64).map_err(e)?;
            let mut out = Vec::new();
            if let Err(err) = self.mft.ProcessInput(0, &sample, 0) {
                if err.code() != MF_E_NOTACCEPTING {
                    return Err(e(err));
                }
                self.drain(&mut out)?;
                self.mft.ProcessInput(0, &sample, 0).map_err(e)?;
            }
            self.drain(&mut out)?;
            Ok(out)
        }
    }

    fn drain(&mut self, out: &mut Vec<u8>) -> Result<(), String> {
        unsafe {
            loop {
                let provided = if self.provides_samples {
                    None
                } else {
                    let s = MFCreateSample().map_err(e)?;
                    let b = MFCreateMemoryBuffer(self.out_size).map_err(e)?;
                    s.AddBuffer(&b).map_err(e)?;
                    Some(s)
                };
                let mut bufs = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: ManuallyDrop::new(provided),
                    dwStatus: 0,
                    pEvents: ManuallyDrop::new(None),
                }];
                let mut status = 0u32;
                let r = self.mft.ProcessOutput(0, &mut bufs, &mut status);
                let sample = ManuallyDrop::take(&mut bufs[0].pSample);
                drop(ManuallyDrop::take(&mut bufs[0].pEvents));
                match r {
                    Ok(()) => {
                        let Some(sample) = sample else { continue };
                        let b = sample.ConvertToContiguousBuffer().map_err(e)?;
                        let mut p = std::ptr::null_mut();
                        let mut len = 0u32;
                        b.Lock(&mut p, None, Some(&mut len)).map_err(e)?;
                        out.extend_from_slice(std::slice::from_raw_parts(p, len as usize));
                        b.Unlock().map_err(e)?;
                    }
                    Err(err) if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                    Err(err) if err.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        // Take whatever output format it now offers.
                        let t = self.mft.GetOutputAvailableType(0, 0).map_err(e)?;
                        self.mft.SetOutputType(0, &t, 0).map_err(e)?;
                    }
                    Err(err) => return Err(e(err)),
                }
            }
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self
                .mft
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
        }
    }
}

/// BGRA or RGBA (`rgba`) pixels to NV12, BT.709 limited range. `w` and `h`
/// are the (even) output size; `stride` is the source row length in pixels.
pub fn to_nv12(src: &[u8], stride: usize, w: usize, h: usize, rgba: bool, out: &mut Vec<u8>) {
    out.resize(w * h * 3 / 2, 0);
    let (ri, bi) = if rgba { (0, 2) } else { (2, 0) };
    let (y_plane, uv) = out.split_at_mut(w * h);
    for y in (0..h).step_by(2) {
        for x in (0..w).step_by(2) {
            let (mut rs, mut gs, mut bs) = (0i32, 0i32, 0i32);
            for (dy, dx) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                let i = ((y + dy) * stride + x + dx) * 4;
                let (r, g, b) = (
                    i32::from(src[i + ri]),
                    i32::from(src[i + 1]),
                    i32::from(src[i + bi]),
                );
                y_plane[(y + dy) * w + x + dx] = (((47 * r + 157 * g + 16 * b + 128) >> 8) + 16) as u8;
                rs += r;
                gs += g;
                bs += b;
            }
            let (r, g, b) = (rs / 4, gs / 4, bs / 4);
            let o = (y / 2) * w + x;
            uv[o] = (((-26 * r - 87 * g + 112 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
            uv[o + 1] = (((112 * r - 102 * g - 10 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
        }
    }
}

pub use crate::h264::{codec_string, is_key};
