#![doc = include_str!("../API.md")]

mod apple;
#[path = "../sony/auth.rs"]
mod auth;
mod observation;
mod sony;
mod stream;

pub use apple::{detect, list_sdi};
pub use auth::SonyAuth;
pub use sony::sony_connection_support;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SonyChallenge {
    pub mac: String,
    pub fingerprint: String,
}
use std::{path::PathBuf, sync::Arc, time::Instant};
pub use stream::Inputs;

#[derive(Clone, Debug)]
pub struct Config {
    pub mode: Mode,
    pub sdi_id: Option<String>,
    pub sony_id: Option<String>,
    pub sony_helper: Option<PathBuf>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    WifiOnly,
    WifiPreferred,
    SdiOnly,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Sony,
    Sdi,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    Disabled,
    Connecting,
    Live,
    Lost,
    Stopped,
}
#[derive(Clone, Debug)]
pub struct Device {
    pub id: String,
    pub name: String,
}
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub signal: Signal,
    pub error: Option<String>,
    pub frame: Option<Arc<Frame>>,
}
#[derive(Debug)]
pub struct Frame {
    pub source: Source,
    pub seq: u64,
    pub received_at: Instant,
    pub image: Image,
    pub people: Vec<Person>,
}
#[derive(Clone, Debug)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}
#[derive(Clone, Debug)]
pub struct Person {
    pub bounds: [f32; 4],
    pub head_top: Option<f32>,
    pub torso: [f32; 2],
    pub shoulders: Option<f32>,
    /// Normalized distance from the image top to the midpoint of two visible shoulders.
    pub shoulder_y: Option<f32>,
    pub torso_height: Option<f32>,
    pub appearance: Option<[f32; 3]>,
    pub confidence: f32,
}

struct Sample {
    image: Image,
    received_at: Instant,
}
