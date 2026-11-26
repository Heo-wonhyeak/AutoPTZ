//! PEAK PCAN-Gateways developer documentation §1.3.2. Classic CAN only.
use std::io;
use std::net::UdpSocket;

use crate::{protocol::Decoder, GatewayConfig};

pub(crate) const TX: u32 = 0x223;
pub(crate) const RX: u32 = 0x222;
const RECORD: usize = 36;
const MAX_RECORDS: usize = 15;
// §1.3.2 pp. 13–16 and §3.3.5 "fpp": up to 15 records, up to 96 bytes each.
const MAX_DATAGRAM: usize = MAX_RECORDS * 96;

pub(crate) fn records(id: u32, packet: &[u8], output: &mut Vec<u8>) {
    for fragment in packet.chunks(8) {
        let mut record = [0; RECORD];
        record[..4].copy_from_slice(&[0, 36, 0, 0x80]);
        record[21] = fragment.len() as u8;
        record[24..28].copy_from_slice(&id.to_be_bytes());
        record[28..28 + fragment.len()].copy_from_slice(fragment);
        output.extend(record);
    }
}

pub(crate) fn decode(
    mut data: &[u8],
    id: u32,
    decoder: &mut Decoder,
    mut accept: impl FnMut(&[u8]),
) {
    // Preflight the whole datagram so a malformed suffix cannot commit a partial reply.
    let mut records: [&[u8]; MAX_RECORDS] = [&[]; MAX_RECORDS];
    let mut count = 0;
    while !data.is_empty() {
        if data.len() < 4 || count == MAX_RECORDS {
            return;
        }
        let len = usize::from(u16::from_be_bytes([data[0], data[1]]));
        if !(4..=96).contains(&len) || len > data.len() {
            return;
        }
        (records[count], data) = data.split_at(len);
        count += 1;
    }
    for record in &records[..count] {
        if record.len() == RECORD
            && record[2..4] == [0, 0x80]
            && record[21] <= 8
            && record[22..24] == [0, 0]
            && record[24..28] == id.to_be_bytes()
        {
            decoder.push(&record[28..28 + usize::from(record[21])], &mut accept);
        }
    }
}

pub(crate) struct Peak {
    socket: UdpSocket,
    config: GatewayConfig,
    decoder: Decoder,
}

impl Peak {
    pub(crate) fn open(config: GatewayConfig) -> io::Result<Self> {
        let socket = UdpSocket::bind(config.local)?;
        socket.set_nonblocking(true)?;
        Ok(Self {
            socket,
            config,
            decoder: Decoder::default(),
        })
    }

    pub(crate) fn send(&self, packets: &[Vec<u8>]) -> io::Result<()> {
        // All fragments of a command (and both stop frames) travel together.
        // No application send queue. WouldBlock fails this session.
        let mut datagram = Vec::new();
        for packet in packets {
            records(TX, packet, &mut datagram);
        }
        if self.socket.send_to(&datagram, self.config.gateway)? != datagram.len() {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "short PEAK UDP send",
            ));
        }
        Ok(())
    }

    pub(crate) fn receive(&mut self, mut accept: impl FnMut(&[u8])) -> io::Result<()> {
        // One extra byte makes an oversized/truncated datagram distinguishable.
        let mut buffer = [0; MAX_DATAGRAM + 1];
        for _ in 0..32 {
            match self.socket.recv_from(&mut buffer) {
                Ok((n, peer)) if peer.ip() == *self.config.gateway.ip() => {
                    decode(&buffer[..n], RX, &mut self.decoder, &mut accept);
                }
                Ok(_) => (),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}
