use crate::settings::InputMode;
use autoptz_video::{Signal, Source};
use std::time::{Duration, Instant};

pub struct Routing {
    pub active: Option<Source>,
    aux_latched: bool,
    startup: Option<Instant>,
}
impl Default for Routing {
    fn default() -> Self {
        Self {
            active: None,
            aux_latched: false,
            startup: Some(Instant::now()),
        }
    }
}
impl Routing {
    pub fn update(&mut self, mode: InputMode, wifi: bool, sdi: bool, return_wifi: bool) -> bool {
        self.update_signal(
            mode,
            if wifi { Signal::Live } else { Signal::Lost },
            sdi,
            return_wifi,
            Instant::now(),
        )
    }
    pub fn update_signal(
        &mut self,
        mode: InputMode,
        signal: Signal,
        sdi: bool,
        return_wifi: bool,
        now: Instant,
    ) -> bool {
        let wifi = signal == Signal::Live;
        let waiting = signal == Signal::Connecting
            && self
                .startup
                .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(3));
        if !waiting {
            self.startup = None;
        }
        if return_wifi && wifi {
            self.aux_latched = false
        }
        let next = match mode {
            InputMode::Wifi => wifi.then_some(Source::Sony),
            InputMode::Sdi => sdi.then_some(Source::Sdi),
            InputMode::Auto if self.aux_latched => sdi.then_some(Source::Sdi),
            InputMode::Auto if wifi => Some(Source::Sony),
            InputMode::Auto if sdi && !waiting => {
                self.aux_latched = true;
                Some(Source::Sdi)
            }
            _ => None,
        };
        let changed = next != self.active;
        self.active = next;
        changed
    }
    pub fn can_return(&self, mode: InputMode, wifi: bool) -> bool {
        mode == InputMode::Auto && self.aux_latched && wifi
    }
}
