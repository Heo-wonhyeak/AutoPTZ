#[derive(Clone, Copy, Debug)]
pub struct LensPoint {
    pub position: u16,
    pub horizontal_fov_deg: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct LensCalibration {
    pub wide: LensPoint,
    pub mid: LensPoint,
    pub tele: LensPoint,
}

impl LensCalibration {
    pub fn is_valid(&self) -> bool {
        let [a, b, c] = [self.wide, self.mid, self.tele];
        let positions = (a.position < b.position && b.position < c.position)
            || (a.position > b.position && b.position > c.position);
        positions
            && [a, b, c].iter().all(|p| {
                p.position <= 4095 && p.horizontal_fov_deg > 0.0 && p.horizontal_fov_deg < 180.0
            })
            && a.horizontal_fov_deg > b.horizontal_fov_deg
            && b.horizontal_fov_deg > c.horizontal_fov_deg
    }

    fn contains(&self, position: u16) -> bool {
        position_range(self.wide.position, self.tele.position).contains(&position)
    }

    /// Inverse mapping for displaying feedback or feeding a relative framing controller.
    pub fn fraction(&self, position: u16) -> Option<f32> {
        if !self.is_valid() || !self.contains(position) {
            return None;
        }
        let (a, b) = if position.abs_diff(self.wide.position)
            <= self.mid.position.abs_diff(self.wide.position)
        {
            (self.wide, self.mid)
        } else {
            (self.mid, self.tele)
        };
        let t =
            f32::from(position.abs_diff(a.position)) / f32::from(b.position.abs_diff(a.position));
        let field = a.horizontal_fov_deg + t * (b.horizontal_fov_deg - a.horizontal_fov_deg);
        Some(
            (self.wide.horizontal_fov_deg - field)
                / (self.wide.horizontal_fov_deg - self.tele.horizontal_fov_deg),
        )
    }

    pub(crate) fn step(&self, current: u16, fraction: f32, max_step: u16) -> Option<u16> {
        if !self.contains(current) {
            return None;
        }
        let field = self.wide.horizontal_fov_deg
            + fraction.clamp(0.0, 1.0)
                * (self.tele.horizontal_fov_deg - self.wide.horizontal_fov_deg);
        let (a, b) = if field >= self.mid.horizontal_fov_deg {
            (self.wide, self.mid)
        } else {
            (self.mid, self.tele)
        };
        let t = (field - a.horizontal_fov_deg) / (b.horizontal_fov_deg - a.horizontal_fov_deg);
        let target = (f32::from(a.position) + t * (f32::from(b.position) - f32::from(a.position)))
            .round() as u16;
        let target = target
            .clamp(a.position.min(b.position), a.position.max(b.position))
            .clamp(
                current.saturating_sub(max_step),
                current.saturating_add(max_step),
            );
        (target != current).then_some(target)
    }
}
pub(crate) fn position_range(a: u16, b: u16) -> std::ops::RangeInclusive<u16> {
    a.min(b)..=a.max(b)
}
