//! DJI R SDK v2.5 §§2.1–2.3, 3.2–3.4. The reflected working seed
//! in DJI's custom_crc16.h and custom_crc32.h is 0x3aa3 for both widths.

pub(crate) const SPEED: u8 = 0x01;
pub(crate) const ANGLE: u8 = 0x02;
pub(crate) const FOCUS: u8 = 0x12;
pub(crate) const SET: u8 = 0x0e;
pub(crate) const QUERY: u8 = 0x03;
pub(crate) const REPLY: u8 = 0x20;

pub(super) fn reflected_crc(bytes: &[u8], reflected_poly: u32, mut result: u32) -> u32 {
    for byte in bytes {
        result ^= u32::from(*byte);
        for _ in 0..8 {
            result = if result & 1 == 0 {
                result >> 1
            } else {
                (result >> 1) ^ reflected_poly
            };
        }
    }
    result
}

fn crc(bytes: &[u8], reflected_poly: u32) -> u32 {
    reflected_crc(bytes, reflected_poly, 0x3aa3)
}

pub(crate) fn packet(seq: u16, kind: u8, id: u8, payload: &[u8]) -> Vec<u8> {
    let length = (18 + payload.len()) as u16;
    let mut buf = vec![0xaa];
    buf.extend(length.to_le_bytes());
    buf.extend([kind, 0, 0, 0, 0]);
    buf.extend(seq.to_le_bytes());
    buf.extend((crc(&buf, 0xa001) as u16).to_le_bytes());
    buf.extend([SET, id]);
    buf.extend(payload);
    buf.extend(crc(&buf, 0xedb8_8320).to_le_bytes());
    buf
}

pub(crate) fn speed(pan: i16, tilt: i16, take_control: bool) -> [u8; 7] {
    // Figure 8, bit 3: the framing controller already scales speed for focal length.
    let ctrl = if take_control { 0x80 | 0x08 } else { 0 };
    axes_with_control(pan, tilt, ctrl)
}

pub(super) fn axes_with_control(pan: i16, tilt: i16, ctrl: u8) -> [u8; 7] {
    let [y0, y1] = pan.to_le_bytes();
    let [p0, p1] = tilt.to_le_bytes();
    [y0, y1, 0, 0, p0, p1, ctrl]
}

#[derive(Default)]
pub(crate) struct Decoder {
    bytes: Vec<u8>,
}

impl Decoder {
    /// Fragments contain at most eight bytes. Re-scan after loss or bad CRC.
    pub(crate) fn push(&mut self, fragment: &[u8], mut accept: impl FnMut(&[u8])) {
        self.bytes.extend(fragment);
        loop {
            let Some(start) = self.bytes.iter().position(|b| *b == 0xaa) else {
                self.bytes.clear();
                return;
            };
            self.bytes.drain(..start);
            if self.bytes.len() < 12 {
                return;
            }
            let b = &self.bytes;
            let len = u16::from_le_bytes([b[1], b[2]]) as usize;
            let header_ok = (18..=1023).contains(&len)
                && b[3] & 0xc0 == 0
                && b[4..8] == [0; 4]
                && b[10..12] == (crc(&b[..10], 0xa001) as u16).to_le_bytes();
            if header_ok {
                if b.len() < len {
                    return;
                }
                if b[len - 4..len] == crc(&b[..len - 4], 0xedb8_8320).to_le_bytes() {
                    accept(&b[..len]);
                    self.bytes.drain(..len);
                    continue;
                }
            }
            self.bytes.drain(..1);
        }
    }
}
