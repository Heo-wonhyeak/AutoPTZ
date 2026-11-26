use crate::{
    settings::{nominal_focal_mm, InputMode},
    tracking::{Demand, CROWN_TO_FOOT, CROWN_TO_SHOULDERS, SHOULDER_SPAN},
};
use autoptz_video::{Frame, Image, Person, Signal, Snapshot, Source};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Scene {
    #[default]
    Still,
    Walk,
    Hand,
    Cross,
    Hidden,
    Distance,
    Offscreen,
    Telephoto,
    Telephoto150,
    Telephoto300,
}
impl Scene {
    pub fn telephoto(self) -> bool {
        matches!(
            self,
            Self::Telephoto | Self::Telephoto150 | Self::Telephoto300
        )
    }
    fn delay(self) -> Duration {
        Duration::from_millis(match self {
            Self::Telephoto150 => 150,
            Self::Telephoto300 => 300,
            _ => 0,
        })
    }
}
const START_ZOOM: f32 = 0.35;
const CANVAS_W: f32 = 960.;
const CANVAS_H: f32 = 540.;

/// Uncropped drawing geometry. A partially visible figure is still painted
/// when there are too few visible landmarks to recognize the person.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct Figure {
    pub x: f32,
    pub head: f32,
    pub size: f32,
    pub teal: bool,
    pub hand: bool,
}
impl Figure {
    fn observation(self) -> Option<Person> {
        let dy = |px| self.head + px * self.size / CANVAS_H;
        let dx = |px| self.x + px * self.size / CANVAS_W;
        let inside = |v: f32| (0.0..=1.).contains(&v);
        let shoulder_y = dy(CROWN_TO_SHOULDERS);
        let hip_y = dy(260.);
        if !inside(self.x) || !inside(shoulder_y) {
            return None;
        }
        let span = SHOULDER_SPAN * self.size / CANVAS_W;
        let shoulders =
            (inside(dx(-SHOULDER_SPAN / 2.)) && inside(dx(SHOULDER_SPAN / 2.))).then_some(span);
        let torso_height = inside(hip_y).then_some(hip_y - shoulder_y);
        let shirt_y =
            shoulder_y + torso_height.map_or(0.32 * span * CANVAS_W / CANVAS_H, |h| h / 2.);
        Some(Person {
            bounds: [
                dx(-90.).max(0.),
                dy(if self.hand { -35. } else { 0. }).max(0.),
                dx(81.).min(1.),
                dy(CROWN_TO_FOOT).min(1.),
            ],
            torso: [self.x, shirt_y.min(1.)],
            head_top: inside(self.head).then_some(self.head),
            shoulders,
            shoulder_y: shoulders.map(|_| shoulder_y),
            torso_height,
            confidence: 0.97,
            appearance: shoulders.map(|_| {
                if self.teal {
                    [0.13, 0.60, 0.63]
                } else {
                    [0.75, 0.42, 0.23]
                }
            }),
        })
    }
}

pub struct Rehearsal {
    pub wifi: bool,
    pub sdi: bool,
    pub control: bool,
    pub scene: Scene,
    pub zoom: f32,
    pub lens_index: usize,
    poses: VecDeque<(Instant, [f32; 2], f32)>,
    offset: [f32; 2],
    epoch: Instant,
    last: Option<Instant>,
    seq: u64,
    frames: [Option<Arc<Frame>>; 2],
    figures: [Vec<Figure>; 2],
}
impl Rehearsal {
    pub fn new(now: Instant) -> Self {
        Self {
            wifi: true,
            sdi: true,
            control: true,
            scene: Scene::Still,
            zoom: START_ZOOM,
            lens_index: 0,
            poses: VecDeque::new(),
            offset: [0.; 2],
            epoch: now,
            last: None,
            seq: 0,
            frames: [None, None],
            figures: Default::default(),
        }
    }
    pub fn scene(&mut self, scene: Scene) {
        if scene == Scene::Offscreen {
            self.zoom = START_ZOOM;
            // Positive camera pan brings the presenter back from the right.
            self.offset = [-0.82, 0.];
            self.last = None;
        }
        self.scene = scene;
        self.epoch = Instant::now();
        self.poses.clear();
        if scene.telephoto() {
            self.zoom = 0.85;
            let mag = nominal_focal_mm(self.lens_index, self.zoom)
                / nominal_focal_mm(self.lens_index, START_ZOOM);
            // Reproduce the operator's initial composition before closing the loop.
            self.offset = [0., (0.058 - 0.5) / mag - (0.14 - 0.5)];
            self.last = None;
        }
    }
    pub fn tick(&mut self, now: Instant, m: Demand, mode: InputMode) {
        let dt = self
            .last
            .map_or(0.04, |t| now.saturating_duration_since(t).as_secs_f32());
        if dt < 0.04 {
            return;
        }
        self.last = Some(now);
        self.seq += 1;
        let reference = nominal_focal_mm(self.lens_index, START_ZOOM) / 23.3;
        let interval = dt.min(0.1);
        self.offset[0] =
            (self.offset[0] + (m.pan * interval).to_radians().tan() * reference).clamp(-1.2, 1.2);
        self.offset[1] = (self.offset[1]
            + (m.tilt * interval).to_radians().tan() * reference * 16. / 9.)
            .clamp(-1.2, 1.2);
        if let Some(z) = m.zoom {
            self.zoom += (z.clamp(0., 1.) - self.zoom).clamp(-0.004, 0.004)
        }
        let t = now.saturating_duration_since(self.epoch).as_secs_f32();
        let moving = if self.scene == Scene::Walk {
            (t * 0.8).sin() * 0.16
        } else {
            0.
        };
        // Only the observed pose is delayed; no past drive command is replayed.
        self.poses.push_back((now, self.offset, self.zoom));
        while self
            .poses
            .get(1)
            .is_some_and(|p| now.duration_since(p.0) >= self.scene.delay())
        {
            self.poses.pop_front();
        }
        let (_, offset, visible_zoom) = self.poses[0];
        let focal = nominal_focal_mm(self.lens_index, visible_zoom);
        let mag = focal / nominal_focal_mm(self.lens_index, START_ZOOM);
        // At this stage distance 80 mm draws the presenter at design size.
        // Both lenses see the same person at the same distance at equal focal lengths.
        let size = focal / 80.
            * if self.scene == Scene::Distance {
                0.76 + 0.14 * (t * 0.45).cos()
            } else {
                1.
            };
        for (i, s) in [Source::Sony, Source::Sdi].iter().enumerate() {
            let figures = &mut self.figures[i];
            figures.clear();
            let allowed = if i == 0 {
                self.wifi && mode != InputMode::Sdi
            } else {
                self.sdi && mode != InputMode::Wifi
            };
            if !allowed {
                self.frames[i] = None;
                continue;
            }
            let cam = if i == 1 { 0.015 } else { 0. };
            let project = |position: f32| 0.5 + (position - 0.5) * mag + cam;
            let x = project(0.39 + moving - offset[0]);
            let head = project(0.14 + offset[1]);
            if self.scene != Scene::Hidden {
                figures.push(Figure {
                    x,
                    head,
                    size,
                    teal: true,
                    hand: self.scene == Scene::Hand,
                });
            }
            let bx = if self.scene == Scene::Cross {
                x + 0.37 * (t * 0.65).cos()
            } else {
                project(0.77 - offset[0])
            };
            figures.push(Figure {
                x: bx,
                head: project(0.20 + offset[1]),
                size: 0.92 * focal / nominal_focal_mm(0, START_ZOOM),
                teal: false,
                hand: false,
            });
            let people = figures.iter().filter_map(|f| f.observation()).collect();
            self.frames[i] = Some(Arc::new(Frame {
                source: *s,
                seq: self.seq,
                received_at: now,
                image: Image {
                    width: 960,
                    height: 540,
                    bgra: Vec::new(),
                },
                people,
            }));
        }
    }
    pub fn figures(&self, source: Source) -> &[Figure] {
        &self.figures[if source == Source::Sony { 0 } else { 1 }]
    }
    pub fn snapshot(&self, source: Source, mode: InputMode) -> Snapshot {
        let disabled = matches!(
            (source, mode),
            (Source::Sony, InputMode::Sdi) | (Source::Sdi, InputMode::Wifi)
        );
        let frame = self.frames[if source == Source::Sony { 0 } else { 1 }].clone();
        let signal = if disabled {
            Signal::Disabled
        } else if frame.is_some() {
            Signal::Live
        } else {
            Signal::Lost
        };
        Snapshot {
            signal,
            error: None,
            frame,
        }
    }
}
pub const PREVIEW_AGE: Duration = Duration::from_millis(750);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shoulder_line_matches_drawing_when_the_shirt_is_clipped() {
        let figure = Figure {
            x: 0.5,
            head: 0.15,
            size: 4.,
            teal: true,
            hand: false,
        };
        let p = figure.observation().unwrap();
        assert_eq!(
            p.shoulder_y,
            Some(figure.head + CROWN_TO_SHOULDERS * figure.size / CANVAS_H)
        );
        assert_eq!(p.torso[1], 1.);
        assert_eq!(p.torso_height, None);

        for x in [0.1, 0.9] {
            let cropped = Figure { x, ..figure }.observation().unwrap();
            assert_eq!(cropped.shoulder_y, None);
            assert_eq!(cropped.shoulders, None);
        }
    }
}
