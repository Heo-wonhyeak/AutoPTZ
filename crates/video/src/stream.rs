use crate::{
    apple, sony, Config, Frame, Mode, Sample, Signal, Snapshot, SonyAuth, SonyChallenge, Source,
};
use std::{
    io,
    sync::{Arc, Condvar, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub(crate) const STALE: Duration = Duration::from_secs(2);
const RETRY: Duration = Duration::from_secs(1);
const POLL: Duration = Duration::from_millis(12);
struct Pending {
    sample: Sample,
    seq: u64,
    generation: u64,
}
struct State {
    snapshot: Snapshot,
    last_id: Option<String>,
    challenge: Option<SonyChallenge>,
    pending: Option<Pending>,
    generation: u64,
    seq: u64,
    stopped: bool,
}
struct Slot {
    state: Mutex<State>,
    changed: Condvar,
}

impl Slot {
    fn new(enabled: bool) -> Self {
        let signal = if enabled {
            Signal::Connecting
        } else {
            Signal::Disabled
        };
        Self {
            state: Mutex::new(State {
                snapshot: Snapshot {
                    signal,
                    error: None,
                    frame: None,
                },
                pending: None,
                last_id: None,
                challenge: None,
                generation: 0,
                seq: 0,
                stopped: false,
            }),
            changed: Condvar::new(),
        }
    }
    fn stopped(&self) -> bool {
        self.state.lock().unwrap().stopped
    }
    fn wait(&self, delay: Duration) -> bool {
        let (state, _) = self
            .changed
            .wait_timeout_while(self.state.lock().unwrap(), delay, |s| !s.stopped)
            .unwrap();
        state.stopped
    }
    fn submit(&self, sample: Sample) {
        let mut s = self.state.lock().unwrap();
        if s.stopped {
            return;
        }
        s.seq += 1;
        s.pending = Some(Pending {
            sample,
            seq: s.seq,
            generation: s.generation,
        });
        self.changed.notify_all();
    }
    fn lose(&self, error: String) {
        self.record_loss(error, None)
    }
    fn record_loss(&self, error: String, challenge: Option<SonyChallenge>) {
        let mut s = self.state.lock().unwrap();
        if s.stopped {
            return;
        }
        s.generation += 1;
        s.challenge = challenge;
        s.pending = None;
        s.snapshot = Snapshot {
            signal: Signal::Lost,
            error: Some(error),
            frame: None,
        };
    }
    fn retry_after(&self, error: sony::Error) -> bool {
        match error {
            sony::Error::Timeout => {
                self.lose(
                    "Sony 응답 시간이 초과됐습니다. 카메라와 Wi-Fi 연결을 확인하세요.".into(),
                );
                true
            }
            sony::Error::Retry(e) => {
                self.lose(e);
                true
            }
            sony::Error::Settings(e, challenge) => {
                self.record_loss(e, challenge);
                false
            }
        }
    }
    fn stop(&self) {
        let mut s = self.state.lock().unwrap();
        if s.snapshot.signal != Signal::Disabled {
            s.snapshot = Snapshot {
                signal: Signal::Stopped,
                error: None,
                frame: None,
            };
        }
        s.stopped = true;
        s.pending = None;
        self.changed.notify_all();
    }
    fn analyze(&self, source: Source) {
        loop {
            let mut s = self
                .changed
                .wait_while(self.state.lock().unwrap(), |s| {
                    !s.stopped && s.pending.is_none()
                })
                .unwrap();
            if s.stopped {
                return;
            }
            let Pending {
                sample,
                seq,
                generation,
            } = s.pending.take().unwrap();
            drop(s);
            let people = apple::detect(&sample.image);
            let mut s = self.state.lock().unwrap();
            if s.stopped || generation != s.generation {
                continue;
            }
            s.snapshot = match people {
                Ok(people) if sample.received_at.elapsed() <= STALE => Snapshot {
                    signal: Signal::Live,
                    error: None,
                    frame: Some(Arc::new(Frame {
                        source,
                        seq,
                        received_at: sample.received_at,
                        image: sample.image,
                        people,
                    })),
                },
                result => Snapshot {
                    signal: Signal::Lost,
                    error: Some(match (source, result.err()) {
                        (Source::Sony, Some(e)) => format!(
                            "Wi-Fi 영상에서 인물을 분석하지 못했습니다. 입력을 확인하세요. ({e})"
                        ),
                        (Source::Sony, None) => {
                            "Wi-Fi 영상 분석이 지연됐습니다. 네트워크와 영상 상태를 확인하세요."
                                .into()
                        }
                        (Source::Sdi, e) => e.unwrap_or_else(|| "Vision frame expired".into()),
                    }),
                    frame: None,
                },
            };
        }
    }
    fn snapshot(&self) -> Snapshot {
        let s = self.state.lock().unwrap();
        if let Some(frame) = s
            .snapshot
            .frame
            .as_ref()
            .filter(|f| f.received_at.elapsed() > STALE)
        {
            return Snapshot {
                signal: Signal::Lost,
                error: Some(if frame.source == Source::Sony {
                    "Wi-Fi 영상이 지연됐습니다. 카메라와 네트워크를 확인하세요.".into()
                } else {
                    "Last analyzed frame expired".into()
                }),
                frame: None,
            };
        }
        s.snapshot.clone()
    }
}

fn receive(source: Source, mut config: Config, slot: &Slot, auth: Option<SonyAuth>) {
    while !slot.stopped() {
        let stream = (|| {
            let mut feed = match source {
                Source::Sdi => Feed::Sdi(apple::Capture::open(config.sdi_id.as_deref())?),
                Source::Sony => {
                    Feed::Sony(sony::Camera::open(&mut config, auth.as_ref(), &|| {
                        slot.stopped()
                    })?)
                }
            };
            slot.state.lock().unwrap().last_id = match source {
                Source::Sony => config.sony_id.clone(),
                Source::Sdi => config.sdi_id.clone(),
            };
            let mut last = Instant::now();
            while !slot.stopped() {
                let result = match &mut feed {
                    Feed::Sdi(c) => c.poll().map_err(sony::Error::from),
                    Feed::Sony(c) => c.poll(&|| slot.stopped()),
                };
                match result {
                    Ok(Some(sample)) if sample.received_at.elapsed() <= STALE => {
                        last = sample.received_at;
                        slot.submit(sample);
                    }
                    Ok(_) if last.elapsed() < STALE => {}
                    Ok(_) => {
                        slot.lose(match source {
                            Source::Sony => "2초 동안 새 Wi-Fi 영상이 없습니다. 카메라와 네트워크를 확인하세요.",
                            Source::Sdi => "No fresh video sample within 2 s",
                        }.into());
                        break;
                    }
                    Err(e) => {
                        return Ok(slot.retry_after(e));
                    }
                }
                if slot.wait(POLL) {
                    break;
                }
            }
            Ok::<bool, sony::Error>(true)
        })();
        if !stream.unwrap_or_else(|e| slot.retry_after(e)) || slot.wait(RETRY) {
            break;
        }
    }
}
enum Feed {
    Sdi(apple::Capture),
    Sony(sony::Camera),
}

pub struct Inputs {
    slots: [Arc<Slot>; 2],
    threads: Vec<JoinHandle<()>>,
}
impl Inputs {
    pub fn start(config: Config) -> io::Result<Self> {
        Self::with_receiver(config, None, receive)
    }
    pub fn start_with_sony_auth(config: Config, auth: SonyAuth) -> io::Result<Self> {
        Self::with_receiver(config, Some(auth), receive)
    }
    fn with_receiver(
        config: Config,
        mut auth: Option<SonyAuth>,
        run: fn(Source, Config, &Slot, Option<SonyAuth>),
    ) -> io::Result<Self> {
        let mut inputs = Self {
            slots: [
                Arc::new(Slot::new(config.mode != Mode::SdiOnly)),
                Arc::new(Slot::new(config.mode != Mode::WifiOnly)),
            ],
            threads: Vec::new(),
        };
        for source in [Source::Sony, Source::Sdi] {
            let slot = inputs.slots[source as usize].clone();
            if slot.snapshot().signal == Signal::Disabled {
                continue;
            }
            let analysis = slot.clone();
            inputs.threads.push(
                thread::Builder::new()
                    .name(format!("vision-{source:?}"))
                    .spawn(move || analysis.analyze(source))?,
            );
            let settings = config.clone();
            let secret = if source == Source::Sony {
                auth.take()
            } else {
                None
            };
            inputs.threads.push(
                thread::Builder::new()
                    .name(format!("video-{source:?}"))
                    .spawn(move || run(source, settings, &slot, secret))?,
            );
        }
        Ok(inputs)
    }
    pub fn snapshot(&self, source: Source) -> Snapshot {
        self.slots[source as usize].snapshot()
    }
    pub fn last_device_id(&self, source: Source) -> Option<String> {
        self.slots[source as usize]
            .state
            .lock()
            .unwrap()
            .last_id
            .clone()
    }
    pub fn sony_challenge(&self) -> Option<SonyChallenge> {
        self.slots[Source::Sony as usize]
            .state
            .lock()
            .unwrap()
            .challenge
            .clone()
    }
    pub fn stop(&mut self) {
        for slot in &self.slots {
            slot.stop();
        }
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}
impl Drop for Inputs {
    fn drop(&mut self) {
        self.stop()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Image;
    fn sample(mark: u8) -> Sample {
        Sample {
            received_at: Instant::now(),
            image: Image {
                width: 160,
                height: 120,
                bgra: vec![mark; 160 * 120 * 4],
            },
        }
    }
    #[test]
    fn latest_slot_replaces_pending_and_loss_invalidates_generation() {
        let slot = Slot::new(true);
        slot.submit(sample(12));
        slot.submit(sample(45));
        let mut state = slot.state.lock().unwrap();
        let p = state.pending.take().unwrap();
        assert_eq!((p.seq, p.sample.image.bgra[0]), (2, 45));
        state.snapshot = Snapshot {
            signal: Signal::Live,
            error: None,
            frame: Some(Arc::new(Frame {
                image: p.sample.image,
                people: vec![],
                seq: p.seq,
                source: Source::Sdi,
                received_at: Instant::now() - STALE,
            })),
        };
        drop(state);
        assert!(slot.snapshot().frame.is_none());
        slot.submit(sample(60));
        slot.lose("disconnected".into());
        let s = slot.state.lock().unwrap();
        assert_ne!(s.generation, p.generation);
        assert!(s.pending.is_none() && s.snapshot.frame.is_none());
    }
    #[test]
    fn simultaneous_sources_publish_separate_frames_without_ui_polling() {
        let inputs = Inputs::with_receiver(
            Config {
                mode: Mode::WifiPreferred,
                sony_id: None,
                sdi_id: None,
                sony_helper: None,
            },
            None,
            |source, _, slot, _| {
                let mark = if source == Source::Sdi { 40 } else { 20 };
                while !slot.stopped() {
                    slot.submit(sample(mark));
                    slot.wait(Duration::from_millis(40));
                }
            },
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        for (source, mark) in [(Source::Sony, 20), (Source::Sdi, 40)] {
            loop {
                if let Some(f) = inputs.snapshot(source).frame {
                    assert_eq!(f.source, source);
                    assert_eq!(f.image.bgra[0], mark);
                    break;
                }
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}
