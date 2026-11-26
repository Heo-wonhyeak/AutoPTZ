//! Adapted from aronesztergomi/DJI-Ronin-Bluetooth-Connector (MIT, see LICENSE-MIT).
use super::{Instant, RawRates};
use crate::protocol::{axes_with_control, reflected_crc};

fn header_crc(bytes: &[u8]) -> u8 {
    reflected_crc(bytes, 0x8c, 0x77) as u8
}

fn frame_crc(bytes: &[u8]) -> u16 {
    reflected_crc(bytes, 0x8408, 0x3692) as u16
}

fn command(seq: u16, receiver: u8, flags: u8, set: u8, id: u8, body: &[u8]) -> Vec<u8> {
    let size = (13 + body.len()) as u16 | 0x400;
    let mut bytes = vec![0x55];
    bytes.extend(size.to_le_bytes());
    bytes.push(header_crc(&bytes));
    bytes.extend([2, receiver]);
    bytes.extend(seq.to_le_bytes());
    bytes.extend([flags, set, id]);
    bytes.extend(body);
    bytes.extend(frame_crc(&bytes).to_le_bytes());
    bytes
}

pub(super) fn speed(seq: u16, rates: RawRates) -> Vec<u8> {
    command(
        seq,
        4,
        3,
        4,
        0x0c,
        &axes_with_control(rates.pan, rates.tilt, 0x80),
    )
}

pub(super) fn probe(seq: u16) -> Vec<u8> {
    command(seq, 4, 3, 0, 1, &[])
}

pub(super) fn motor_target(seq: u16, receiver: u8, channel: u8, target: u16) -> Vec<u8> {
    let [lo, hi] = target.to_le_bytes();
    command(seq, receiver, 0, 4, 0x2f, &[1, channel, 2, lo, hi])
}

pub(super) fn version(frame: &[u8], seq: u16) -> Option<String> {
    if frame.len() < 43
        || frame[4..6] != [4, 2]
        || frame[6..8] != seq.to_le_bytes()
        || frame[8] & 0x80 == 0
        || frame[9..12] != [0, 1, 0]
    {
        return None;
    }
    let field = &frame[13..29];
    let end = field.iter().position(|b| *b == 0).unwrap_or(field.len());
    if end == 0
        || !field[..end].iter().all(u8::is_ascii_graphic)
        || field[end..].iter().any(|b| *b != 0)
    {
        return None;
    }
    let hardware = std::str::from_utf8(&field[..end]).ok()?;
    let fw = &frame[29..33];
    Some(format!(
        "{hardware} ({}.{}.{}.{})",
        fw[3], fw[2], fw[1], fw[0]
    ))
}

#[derive(Default)]
pub(super) struct Decoder {
    bytes: Vec<u8>,
    first: Option<Instant>,
}

impl Decoder {
    // A header can declare up to 1023 bytes. Retain only an incomplete frame.
    #[cfg(test)]
    pub(super) fn push(&mut self, bytes: &[u8], mut accept: impl FnMut(&[u8])) {
        self.push_at(bytes, crate::clock::now(), |f, _| accept(f));
    }

    pub(super) fn push_at(
        &mut self,
        bytes: &[u8],
        at: Instant,
        mut accept: impl FnMut(&[u8], Instant),
    ) {
        for fragment in bytes.chunks(512) {
            let mut prior = self.bytes.len();
            self.bytes.extend(fragment);
            loop {
                let first = if prior > 0 {
                    self.first.unwrap_or(at)
                } else {
                    at
                };
                self.first = Some(first);
                let b = &self.bytes;
                let Some(start) = b.iter().position(|&b| b == 0x55) else {
                    self.bytes.clear();
                    break;
                };
                if start > 0 {
                    self.bytes.drain(..start);
                    prior = prior.saturating_sub(start);
                    continue;
                }
                if b.len() < 4 {
                    break;
                }
                let header = u16::from_le_bytes([b[1], b[2]]);
                let len = usize::from(header & 0x3ff);
                if header >> 10 == 1 && len >= 13 && b[3] == header_crc(&b[..3]) {
                    if b.len() < len {
                        break;
                    }
                    if b[len - 2..len] == frame_crc(&b[..len - 2]).to_le_bytes() {
                        accept(&b[..len], first);
                        self.bytes.drain(..len);
                        prior = prior.saturating_sub(len);
                        continue;
                    }
                }
                self.bytes.drain(..1);
                prior = prior.saturating_sub(1);
            }
        }
    }
}
