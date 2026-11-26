use std::{
    io::{self, Read, Write},
    ptr,
};

// Same private-socket record for the app and its independently built helper.
// Each field includes space for the C terminator. Keep secret bytes off Debug,
// argv and the environment, and erase both consumed Strings and owned records.
const FIELD: usize = 256;
const SIZE: usize = FIELD * 2 + 129;
pub(crate) const PROTOCOL: &[u8] = b"autoptz-video/2";

pub struct SonyAuth(Box<[u8; SIZE]>);

fn wipe(bytes: &mut [u8]) {
    for b in bytes {
        unsafe { ptr::write_volatile(b, 0) }
    }
}
impl Drop for SonyAuth {
    fn drop(&mut self) {
        wipe(self.0.as_mut_slice());
    }
}

impl SonyAuth {
    #[allow(dead_code)] // Public app constructor; the standalone helper receives a socket record.
    pub fn new(user: String, password: String, fingerprint: String) -> Result<Self, String> {
        let mut value = Self::empty();
        let mut valid = true;
        for (s, dest) in [user, password, fingerprint]
            .into_iter()
            .zip(value.0.chunks_mut(FIELD))
        {
            let mut bytes = s.into_bytes();
            if bytes.is_empty() || bytes.len() >= dest.len() || bytes.contains(&0) {
                valid = false;
            } else {
                dest[..bytes.len()].copy_from_slice(&bytes);
            }
            wipe(&mut bytes);
        }
        if valid && value.valid() {
            Ok(value)
        } else {
            Err("Invalid Sony credentials or pinned Base64 fingerprint".into())
        }
    }
    pub(crate) fn empty() -> Self {
        Self(Box::new([0; SIZE]))
    }
    pub(crate) fn fields(&self) -> [&[u8]; 3] {
        [
            &self.0[..FIELD],
            &self.0[FIELD..2 * FIELD],
            &self.0[2 * FIELD..],
        ]
    }
    fn valid(&self) -> bool {
        let fields = self.fields();
        if fields.iter().any(|f| match f.iter().position(|b| *b == 0) {
            Some(end) => f[end..].iter().any(|b| *b != 0),
            None => true,
        }) {
            return false;
        }
        if self.0.iter().all(|b| *b == 0) {
            return true;
        }
        fields.iter().all(|f| f[0] != 0)
            && fields[2]
                .iter()
                .take_while(|b| **b != 0)
                .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(b))
    }
    #[allow(dead_code)] // app side of the shared record
    pub(crate) fn send(&self, w: &mut impl Write) -> io::Result<()> {
        w.write_all(self.0.as_slice())
    }
    #[allow(dead_code)] // helper side
    pub(crate) fn receive(r: &mut impl Read) -> io::Result<Self> {
        let mut a = Self::empty();
        r.read_exact(a.0.as_mut_slice())?;
        if a.valid() {
            Ok(a)
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid Sony auth record",
            ))
        }
    }
}
