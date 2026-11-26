use crate::settings::{Settings, Shot, Viewport};
use autoptz_video::Person;
use std::time::{Duration, Instant};

pub const CONTROL_AGE: Duration = Duration::from_millis(180);
pub(crate) const PAN_LIMIT: f32 = 6.;
pub(crate) const TILT_LIMIT: f32 = 4.;
// Front-facing figure on the 960 × 540 rehearsal canvas. Only ratios of these
// lengths are used by the optical controller.
pub(crate) const SHOULDER_SPAN: f32 = 90.;
pub(crate) const CROWN_TO_SHOULDERS: f32 = 102.;
pub(crate) const CROWN_TO_FOOT: f32 = 450.;
// One-sided plausibility check: allow a quarter of the frontal model's
// shoulder span for variation. Bowing can shorten the vertical reference.
const MIN_SPAN_PER_HEAD_HEIGHT: f32 = 0.75 * SHOULDER_SPAN / CROWN_TO_SHOULDERS;
// Even a 30° turn shortens the apparent width to about 87% at the same height.
const MIN_POSE_RATIO_AGREEMENT: f32 = 0.90;
const ZOOM_DEADBAND: f32 = 0.012;

/// Apparent shoulder span in units of the active picture's height. Hands,
/// bounding-box height and motor position are not measurements of body scale.
pub fn measured_size(p: &Person, aspect: f32) -> Option<f32> {
    body_dimensions(p, aspect).map(|d| d.width)
}

#[derive(Clone, Copy)]
struct BodyDimensions {
    width: f32,
    // Observed crown to shoulder line, in the same picture-height units as width.
    height: f32,
}
impl BodyDimensions {
    fn relative_to(self, base: Self) -> Self {
        Self {
            width: self.width / base.width,
            height: self.height / base.height,
        }
    }
}

fn body_dimensions(p: &Person, aspect: f32) -> Option<BodyDimensions> {
    let span = p.shoulders?;
    let head = p.head_top?;
    let shoulder_y = p.shoulder_y?;
    let height = shoulder_y - head;
    let x = p.torso[0];
    let width = span * aspect;
    if !usable(p)
        || !(span > 0. && width.is_finite() && width > 0.)
        || !(shoulder_y <= 1. && height > 0. && width >= height * MIN_SPAN_PER_HEAD_HEIGHT)
        || p.torso_height.is_some_and(|h| !h.is_finite() || h <= 0.)
        || !(x - span * 0.5 > 0. && x + span * 0.5 < 1.)
    {
        return None;
    }
    Some(BodyDimensions { width, height })
}

/// Presets place an anatomical landmark at the bottom of the picture. The
/// full shot leaves 2% below the feet. A current shot has no inferred goal.
pub fn size_goal(shot: Shot, head_goal: f32, captured_size: Option<f32>) -> Option<f32> {
    let (bottom, crown_to_landmark) = match shot {
        Shot::Current => return captured_size.filter(|w| w.is_finite() && *w > 0.),
        Shot::Full => (0.98, CROWN_TO_FOOT),
        Shot::Knee => (1., 345.),
        Shot::Waist => (1., 230.),
        Shot::Bust => (1., 148.),
    };
    let width = (bottom - head_goal) * SHOULDER_SPAN / crown_to_landmark;
    (width.is_finite() && width > 0.).then_some(width)
}

fn zoom_step(
    settings: &Settings,
    z: f32,
    error: f32,
    head: f32,
    axis: f32,
    dt: f32,
) -> Option<f32> {
    if error.abs() <= ZOOM_DEADBAND {
        return None;
    }
    let half_span = |z| (0.5 * settings.horizontal_fov(Some(z)).to_radians()).tan();
    let current_span = half_span(z);
    // Spread the residual scale change over the possible video response delay.
    // Otherwise several commands can cross the goal before the first is seen.
    let max_change = error.abs() * dt / (0.35 + CONTROL_AGE.as_secs_f32());
    let mut target = (z + error.clamp(-0.025, 0.025)).clamp(0., 1.);
    while (target - z).abs() > 0.0001 {
        let mag = current_span / half_span(target);
        let projected = axis + (head - axis) * mag;
        let margin = 0.005_f32.min(head * 0.5).min((1. - head) * 0.5);
        if (mag - 1.).abs() <= max_change && projected >= margin && projected <= 1. - margin {
            return Some(target);
        }
        target = (z + target) * 0.5;
    }
    None
}

/// Compare motor-derived optical magnification with the visible body dimensions.
/// Several contrary samples latch zoom off for operator inspection.
#[derive(Default)]
pub struct ZoomCheck {
    baseline: Option<(f32, BodyDimensions)>,
    contrary: u8,
}
impl ZoomCheck {
    pub fn inconsistent(&mut self, person: &Person, fov: f32, requested: bool) -> bool {
        self.inconsistent_in_view(person, 16. / 9., fov, requested)
    }
    pub fn inconsistent_in_view(
        &mut self,
        person: &Person,
        aspect: f32,
        fov: f32,
        requested: bool,
    ) -> bool {
        let Some(size) = body_dimensions(person, aspect) else {
            *self = Self::default();
            return false;
        };
        let scale = 1.0 / (0.5 * fov.to_radians()).tan();
        let Some((base, body)) = self.baseline else {
            if requested {
                self.baseline = Some((scale, size))
            }
            return false;
        };
        let change = (scale / base).ln();
        if change.abs() < 0.14 {
            self.contrary = 0;
            return false;
        }
        let threshold = change.abs() * 0.3;
        let ratio = size.relative_to(body);
        if ratio.width.ln() * change.signum() < threshold
            && ratio.height.ln() * change.signum() < threshold
        {
            self.contrary = self.contrary.saturating_add(1);
            return self.contrary >= 3;
        }
        self.contrary = 0;
        self.baseline = requested.then_some((scale, size));
        false
    }
}
const REACQUIRE: Duration = Duration::from_millis(650);
fn usable(p: &Person) -> bool {
    p.confidence >= 0.55
        && p.head_top
            .is_some_and(|y| y > 0. && y < p.torso[1] && p.torso[1] <= 1.)
        && p.appearance
            .is_some_and(|a| a.iter().all(|v| (0.0..=1.).contains(v)))
}
pub fn hit(people: &[Person], point: [f32; 2]) -> Option<&Person> {
    let mut hits = people.iter().filter(|p| {
        let [x, y, r, b] = p.bounds;
        (x..=r).contains(&point[0]) && (y..=b).contains(&point[1])
    });
    let p = hits.next()?;
    (hits.next().is_none() && usable(p)).then_some(p)
}

#[derive(Debug, PartialEq)]
pub enum Match {
    Confirmed(usize),
    Waiting,
    Reselect,
}

pub struct Target {
    color: [f32; 3],
    last: [f32; 2],
    shirt: f32,
    hips_visible: bool,
    seen: Instant,
    gap: bool,
    confirmations: u8,
}
impl Target {
    pub fn new(p: &Person, at: Instant) -> Option<Self> {
        usable(p).then(|| Self {
            color: p.appearance.unwrap(),
            last: [p.torso[0], p.head_top.unwrap()],
            shirt: p.torso[1],
            hips_visible: p.torso_height.is_some(),
            seen: at,
            gap: false,
            confirmations: 0,
        })
    }
    pub fn observe(&mut self, people: &[Person], at: Instant) -> Match {
        let elapsed = at.saturating_duration_since(self.seen);
        if elapsed > REACQUIRE {
            return Match::Reselect;
        }
        let radius = (0.055 + elapsed.as_secs_f32() * 0.6).min(0.19);
        let mut matching = people.iter().enumerate().filter(|(_, p)| {
            if !usable(p) {
                return false;
            }
            let rgb = p.appearance.unwrap();
            let color = (0..3)
                .map(|i| (rgb[i] - self.color[i]).abs())
                .fold(0., f32::max);
            // The shirt sampling point moves when hips leave the image in a
            // waist/bust shot. The observed crown is continuous across that cut.
            color < 0.13
                && (p.torso[0] - self.last[0]).hypot(p.head_top.unwrap() - self.last[1]) < radius
                && (p.torso_height.is_some() != self.hips_visible
                    || (p.torso[1] - self.shirt).abs() < radius)
        });
        let Some((i, p)) = matching.next() else {
            self.gap = true;
            self.confirmations = 0;
            return Match::Waiting;
        };
        if matching.next().is_some()
            || people.iter().enumerate().any(|(j, q)| {
                j != i
                    && (q.torso[0] - p.torso[0]).abs() < 0.11
                    && (q.torso[1] - p.torso[1]).abs() < 0.16
            })
        {
            return Match::Reselect;
        }
        if self.gap || elapsed > CONTROL_AGE {
            self.gap = true;
            self.confirmations += 1;
            if self.confirmations < 3 {
                return Match::Waiting;
            }
        }
        self.seen = at;
        self.last = [p.torso[0], p.head_top.unwrap()];
        self.shirt = p.torso[1];
        self.hips_visible = p.torso_height.is_some();
        self.gap = false;
        self.confirmations = 0;
        Match::Confirmed(i)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Demand {
    pub pan: f32,
    pub tilt: f32,
    pub zoom: Option<f32>,
}
#[derive(Default)]
pub struct Framer {
    start_pose: Option<BodyDimensions>,
    previous: Demand,
    correcting_head: bool,
    tilt_step: Option<(Instant, Instant)>,
    at: Option<Instant>,
    previous_vertical_span: Option<f32>,
    stable_since: Option<Instant>,
    base_size: Option<BodyDimensions>,
}
impl Framer {
    /// Capture the selected person's proportions on the same frame as the size goal.
    pub fn capture_pose(&mut self, p: &Person, aspect: f32) {
        self.start_pose = body_dimensions(p, aspect);
    }

    /// Discard motion history during a temporary halt, retaining the operator's start pose.
    pub fn reset_motion(&mut self) {
        *self = Self {
            start_pose: self.start_pose,
            ..Self::default()
        };
    }

    fn dimensions_for_shot(&self, p: &Person, aspect: f32, shot: Shot) -> Option<BodyDimensions> {
        let size = body_dimensions(p, aspect)?;
        if let Some(start) = self.start_pose.filter(|_| shot == Shot::Current) {
            let scale = size.relative_to(start);
            if scale.width.min(scale.height)
                < MIN_POSE_RATIO_AGREEMENT * scale.width.max(scale.height)
            {
                return None;
            }
        }
        Some(size)
    }

    /// Before Start, report a capturable width. During tracking, apply the same
    /// pose check used for optical feedback.
    pub fn measured_size(&self, p: &Person, aspect: f32, shot: Shot) -> Option<f32> {
        self.dimensions_for_shot(p, aspect, shot)
            .map(|size| size.width)
    }

    /// Drop the tilt compensation paired with a rejected optical step. When
    /// headroom needs correcting, there is no zoom step and tilt is retained.
    pub fn withhold_zoom(&mut self, demand: &mut Demand) {
        if demand.zoom.take().is_some() {
            demand.tilt = 0.;
            self.previous.tilt = 0.;
            self.previous.zoom = None;
        }
        self.previous_vertical_span = None;
    }
    pub fn calculate(
        &mut self,
        p: &Person,
        settings: &Settings,
        zoom: Option<f32>,
        aspect: f32,
        at: Instant,
    ) -> Demand {
        self.calculate_in_view(p, settings, zoom, (aspect, 1.), at, Instant::now().max(at))
    }
    pub fn calculate_in_view(
        &mut self,
        p: &Person,
        settings: &Settings,
        zoom: Option<f32>,
        view: (f32, f32),
        at: Instant,
        now: Instant,
    ) -> Demand {
        self.calculate_for_goal(p, settings, zoom, view, settings.headroom, (at, now))
    }
    pub fn calculate_for_goal(
        &mut self,
        p: &Person,
        settings: &Settings,
        zoom: Option<f32>,
        view: (f32, f32),
        head_goal: f32,
        times: (Instant, Instant),
    ) -> Demand {
        let (aspect, width) = view;
        let viewport = Viewport {
            w: width,
            ..Viewport::default()
        };
        self.calculate_for_targets(
            p,
            settings,
            zoom,
            (aspect, viewport),
            head_goal,
            None,
            times,
        )
    }
    #[expect(
        clippy::too_many_arguments,
        reason = "extends calculate_for_goal with the independent start-of-tracking size lock"
    )]
    pub fn calculate_for_targets(
        &mut self,
        p: &Person,
        settings: &Settings,
        zoom: Option<f32>,
        (aspect, viewport): (f32, Viewport),
        head_goal: f32,
        captured_size: Option<f32>,
        (at, now): (Instant, Instant),
    ) -> Demand {
        if !usable(p) {
            self.reset_motion();
            return Demand::default();
        }
        let head = p.head_top.unwrap();
        let horizontal_span = (2. * (settings.horizontal_fov(zoom).to_radians() / 2.).tan())
            .to_degrees()
            * viewport.w;
        let axis = (0.5 - viewport.y) / viewport.h;
        let vertical_span = horizontal_span / aspect;
        let dt = self.at.map_or(0.02, |t| {
            at.saturating_duration_since(t)
                .as_secs_f32()
                .clamp(0., 0.08)
        });
        let slew = |target: f32, limit: f32, prev: f32, invert: bool| {
            let target = if invert { -target } else { target };
            target.clamp(prev - limit * dt * 2., prev + limit * dt * 2.)
        };
        let head_error = head_goal - head;
        let pan_error = p.torso[0] - 0.5;
        let pan = slew(
            pan_error.signum()
                * ((pan_error.abs() - 0.035).max(0.) * horizontal_span).min(PAN_LIMIT),
            PAN_LIMIT,
            self.previous.pan,
            settings.invert_pan,
        );
        // Near one transport quantum, use a short step and wait
        // for an observation captured after the modeled 350 ms response budget.
        self.correcting_head = head_error.abs() > if self.correcting_head { 0.0035 } else { 0.008 };
        let age = now.saturating_duration_since(at).as_secs_f32();
        let angular_error = (head_error.abs() * vertical_span)
            .to_radians()
            .atan()
            .to_degrees();
        let speed = angular_error / (1. + age);
        if self.tilt_step.is_some_and(|(_, see_after)| at >= see_after) {
            self.tilt_step = None;
        }
        let awaiting_step = self.tilt_step.is_some_and(|(stop_at, _)| now >= stop_at);
        let mut tilt = if self.correcting_head && !awaiting_step {
            if speed < 0.15 && self.tilt_step.is_none() {
                let stop_at = now + Duration::from_millis(65);
                self.tilt_step =
                    Some((stop_at, stop_at + Duration::from_millis(350) + CONTROL_AGE));
            }
            slew(
                head_error.signum() * speed.clamp(0.1, TILT_LIMIT),
                TILT_LIMIT,
                self.previous.tilt,
                settings.invert_tilt,
            )
        } else {
            0.
        };
        let mut next = None;
        if let (Some(size), Some(z), Some(goal)) = (
            self.dimensions_for_shot(p, aspect, settings.shot),
            zoom.filter(|z| (0.0..=1.).contains(z)),
            size_goal(
                settings.shot,
                head_goal,
                captured_size.filter(|_| self.start_pose.is_some()),
            ),
        ) {
            // Remove the lens's measured magnification from the two stability
            // samples. A commanded optical step is not a change in body pose.
            let pose = BodyDimensions {
                width: size.width * vertical_span,
                height: size.height * vertical_span,
            };
            let stable = self.base_size.is_some_and(|base| {
                let ratio = pose.relative_to(base);
                (ratio.width - 1.).abs() < 0.09 && (ratio.height - 1.).abs() < 0.12
            });
            if !stable
                || self.correcting_head
                || awaiting_step
                || self
                    .at
                    .is_none_or(|last| at.saturating_duration_since(last) >= CONTROL_AGE)
            {
                self.stable_since = Some(at);
                self.base_size = Some(pose);
            }
            if settings.auto_zoom
                && !self.correcting_head
                && !awaiting_step
                && self
                    .stable_since
                    .is_some_and(|t| at.saturating_duration_since(t) >= Duration::from_millis(450))
            {
                let error = goal / size.width - 1.;
                next = zoom_step(settings, z, error, head, axis, dt);
                // About the optical axis, a verified change of magnification
                // moves the crown even when the presenter is perfectly still.
                // Compensate its measured rate only during consecutive steps
                // in that direction and while the head is inside its deadband.
                if let (Some(target), Some(old_span)) = (next, self.previous_vertical_span) {
                    let change = old_span / vertical_span - 1.;
                    if dt > 0. && change * (target - z) > 0. {
                        let rate = ((axis - head) * change / dt + head_error) * vertical_span;
                        tilt = slew(
                            rate.clamp(-TILT_LIMIT, TILT_LIMIT),
                            TILT_LIMIT,
                            self.previous.tilt,
                            settings.invert_tilt,
                        );
                    }
                }
            }
            self.previous_vertical_span = next.map(|_| vertical_span);
        } else {
            self.base_size = None;
            self.stable_since = None;
            self.previous_vertical_span = None;
        }
        // Preserve sub-step acceleration between frames, but display and simulate
        // the same tenth-degree-per-second steps as the gimbal transport.
        self.previous = Demand {
            pan,
            tilt,
            zoom: next,
        };
        self.at = Some(at);
        let wire_speed = |v: f32| (v * 10.).round() as i16 as f32 / 10.;
        Demand {
            pan: wire_speed(pan),
            tilt: wire_speed(tilt),
            zoom: next,
        }
    }
}
