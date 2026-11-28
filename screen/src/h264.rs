//! H.264 helpers shared by the video engines (Annex B streams).
#![allow(dead_code)]

/// The NAL units in an Annex B stream: (type, unit without start code).
pub fn nal_units(data: &[u8]) -> Vec<(u8, &[u8])> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut v = Vec::new();
    for (k, &s) in starts.iter().enumerate() {
        let mut end = starts.get(k + 1).map(|n| n - 3).unwrap_or(data.len());
        while end > s && data[end - 1] == 0 {
            end -= 1;
        }
        if s < end {
            v.push((data[s] & 0x1f, &data[s..end]));
        }
    }
    v
}

/// The WebCodecs codec string from a stream's SPS (`avc1.PPCCLL`).
pub fn codec_string(data: &[u8]) -> Option<String> {
    nal_units(data)
        .into_iter()
        .find(|(t, u)| *t == 7 && u.len() >= 4)
        .map(|(_, u)| format!("avc1.{:02x}{:02x}{:02x}", u[1], u[2], u[3]))
}

/// The stream holds a key (IDR) frame.
pub fn is_key(data: &[u8]) -> bool {
    nal_units(data).iter().any(|(t, _)| *t == 5)
}
