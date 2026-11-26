use crate::{Image, Person};

#[derive(Clone, Copy, Default)]
#[repr(C)]
pub(crate) struct Joint {
    pub x: f32,
    pub y: f32,
    pub confidence: f32,
}
pub(crate) type Pose = [Joint; 17];

impl Joint {
    fn visible(self) -> bool {
        self.confidence >= 0.35 && (0.0..=1.0).contains(&self.x) && (0.0..=1.0).contains(&self.y)
    }
}
pub(crate) struct Mask<'a> {
    pub bytes: &'a [u8],
    pub w: usize,
    pub h: usize,
    pub stride: usize,
}

fn center(a: Joint, b: Joint) -> Option<[f32; 2]> {
    (a.visible() && b.visible()).then_some([(a.x + b.x) * 0.5, (a.y + b.y) * 0.5])
}

// A foreground mask includes hands and other people. Only trace the connected
// face region in a narrow band anchored by the eyes. Reject implausible runs.
fn head(points: &Pose, others: &[Pose], neck: [f32; 2], aspect: f32, mask: &Mask) -> Option<f32> {
    let eyes = center(points[1], points[2])?;
    let face_scale = neck[1] - eyes[1];
    if face_scale <= 0.01 {
        return None;
    }
    let half_band = (points[1].x - points[2].x).abs() * 0.35;
    let y = ((eyes[1] * mask.h as f32) as usize).min(mask.h - 1);
    // Leaning forward compresses the vertical eye-to-shoulder distance.
    // Shoulder width supplies a second bound in the same image-height units.
    let shoulder_width = (points[5].x - points[6].x).abs() * aspect;
    let reach = (face_scale * 0.95).max(shoulder_width * 0.65);
    let max_run = (reach * mask.h as f32).ceil() as usize;
    // The mask is shared by all people. Withhold a contour when the sampled
    // columns could include a hand, forearm or another detected body.
    let pad = (points[1].x - points[2].x).abs() * 0.75;
    let overlaps = |joints: &[Joint], crown: f32| {
        let mut left = f32::INFINITY;
        let mut right = f32::NEG_INFINITY;
        let mut top = f32::INFINITY;
        let mut bottom = f32::NEG_INFINITY;
        for j in joints.iter().filter(|j| j.visible()) {
            left = left.min(j.x);
            right = right.max(j.x);
            top = top.min(j.y);
            bottom = bottom.max(j.y);
        }
        left <= eyes[0] + half_band + pad
            && right >= eyes[0] - half_band - pad
            && top - crown <= eyes[1] + pad * aspect
            && bottom >= eyes[1] - reach - pad * aspect
    };
    if overlaps(&points[13..15], 0.0)
        || overlaps(&points[15..17], 0.0)
        || others.iter().any(|p| {
            let crown = if p[5].visible() && p[6].visible() {
                (p[5].x - p[6].x).abs() * aspect * 0.65
            } else {
                0.0
            };
            !std::ptr::eq(p, points) && overlaps(p, crown)
        })
    {
        return None;
    }
    let mut tops = Vec::new();
    for dx in [-half_band, 0.0, half_band] {
        let x = (((eyes[0] + dx).clamp(0.0, 1.0) * mask.w as f32) as usize).min(mask.w - 1);
        if mask.bytes[y * mask.stride + x] < 128 {
            continue;
        }
        let mut t = y;
        while t > 0 && y - t <= max_run && mask.bytes[(t - 1) * mask.stride + x] >= 128 {
            t -= 1;
        }
        if y - t <= max_run && (t == 0 || y - t >= 2) {
            tops.push(t);
        }
    }
    if tops.len() < 2 {
        return None;
    }
    tops.sort_unstable();
    Some(tops[tops.len() / 2] as f32 / mask.h as f32)
}

fn color(image: &Image, point: [f32; 2], span: f32) -> Option<[f32; 3]> {
    let (w, h) = (image.width as usize, image.height as usize);
    let x = (point[0] * w as f32) as isize;
    let y = (point[1] * h as f32) as isize;
    let radius = (span * w as f32 * 0.12).clamp(1.0, 24.0) as isize;
    let mut sum = [0.0; 3];
    let mut n = 0;
    for row in (y - radius).max(0)..(y + radius + 1).min(h as isize) {
        for col in (x - radius).max(0)..(x + radius + 1).min(w as isize) {
            let i = (row as usize * w + col as usize) * 4;
            for (ch, value) in sum.iter_mut().enumerate() {
                *value += f32::from(image.bgra[i + 2 - ch]);
            }
            n += 1;
        }
    }
    (n > 0).then(|| sum.map(|v| v / (255.0 * n as f32)))
}

pub(crate) fn observe(
    image: &Image,
    p: &Pose,
    others: &[Pose],
    mask: Option<&Mask>,
) -> Option<Person> {
    let neck = center(p[5], p[6]);
    let hip = center(p[7], p[8]);
    let shoulders = neck.map(|_| (p[5].x - p[6].x).abs()).filter(|s| *s > 0.005);
    let torso_height = neck.zip(hip).map(|(n, h)| h[1] - n[1]).filter(|h| *h > 0.0);
    // For a bust shot the hips may be off screen. Sample the shirt below
    // the shoulder line using the observed span converted to image height.
    let torso = match (neck, hip) {
        (Some(n), Some(h)) => [(n[0] + h[0]) * 0.5, (n[1] + h[1]) * 0.5],
        (Some(n), None) => [
            n[0],
            (n[1] + shoulders.unwrap_or(0.0) * image.width as f32 / image.height as f32 * 0.32)
                .min(1.0),
        ],
        (None, Some(h)) => h,
        _ => return None,
    };
    let aspect = image.width as f32 / image.height as f32;
    let top = neck
        .zip(mask)
        .and_then(|(n, m)| head(p, others, n, aspect, m));
    let mut bounds = [torso[0], top.unwrap_or(torso[1]), torso[0], torso[1]];
    let mut conf = 0.0;
    let mut count = 0;
    for q in p[..13].iter().filter(|q| q.visible()) {
        bounds[0] = bounds[0].min(q.x);
        bounds[1] = bounds[1].min(q.y);
        bounds[2] = bounds[2].max(q.x);
        bounds[3] = bounds[3].max(q.y);
        conf += q.confidence;
        count += 1;
    }
    if count < 3 || bounds[0] >= bounds[2] || bounds[1] >= bounds[3] {
        return None;
    }
    Some(Person {
        bounds,
        head_top: top,
        torso,
        shoulders,
        shoulder_y: neck.map(|n| n[1]),
        torso_height,
        appearance: shoulders.and_then(|span| color(image, torso, span)),
        confidence: conf / count as f32,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shoulder_midpoint_survives_a_clipped_shirt_and_requires_both_joints() {
        let image = Image {
            width: 32,
            height: 32,
            bgra: vec![255; 32 * 32 * 4],
        };
        let mut pose = [Joint::default(); 17];
        for (i, x, y) in [(0, 0.5, 0.5), (5, 0.25, 0.875), (6, 0.75, 0.9375)] {
            pose[i] = Joint {
                x,
                y,
                confidence: 1.,
            };
        }
        let p = observe(&image, &pose, &[], None).unwrap();
        assert_eq!(p.shoulder_y, Some(0.90625));
        assert_eq!(p.torso, [0.5, 1.]);
        assert_eq!(p.torso_height, None);
        assert_eq!(p.appearance, Some([1.; 3]));

        // Visible hips keep the person observable even when one shoulder is missing.
        for i in [7, 8] {
            pose[i] = Joint {
                x: 0.5,
                y: 0.98,
                confidence: 1.,
            };
        }
        for i in [5, 6] {
            let mut incomplete = pose;
            incomplete[i].confidence = 0.2;
            let p = observe(&image, &incomplete, &[], None).unwrap();
            assert_eq!(p.shoulder_y, None);
            assert_eq!(p.torso, [0.5, 0.98]);
            assert_eq!(p.appearance, None);
        }
    }

    #[test]
    fn contour_uses_face_region_and_withholds_missing_anchors() {
        let mut p = [Joint::default(); 17];
        for (i, x, y) in [(1, 0.48, 0.3), (2, 0.52, 0.3), (5, 0.4, 0.5), (6, 0.6, 0.5)] {
            p[i] = Joint {
                x,
                y,
                confidence: 0.9,
            };
        }
        let mut bytes = vec![0; 100 * 100];
        for row in 20..90 {
            bytes[row * 100 + 44..row * 100 + 57].fill(255);
        }
        for row in 2..50 {
            bytes[row * 100 + 36..row * 100 + 42].fill(255);
        } // raised arm
        let mask = Mask {
            bytes: &bytes,
            w: 100,
            h: 100,
            stride: 100,
        };
        assert_eq!(head(&p, &[], [0.5, 0.5], 1.0, &mask), Some(0.2));
        // A hand merging with the crown is within the otherwise plausible run.
        for row in 15..20 {
            bytes[row * 100 + 45..row * 100 + 56].fill(255);
        }
        let mask = Mask {
            bytes: &bytes,
            w: 100,
            h: 100,
            stride: 100,
        };
        p[14] = Joint {
            x: 0.5,
            y: 0.185,
            confidence: 0.9,
        };
        assert_eq!(head(&p, &[], [0.5, 0.5], 1.0, &mask), None);
        p[14] = Joint::default();
        let mut crossed = p;
        crossed[1].y = 0.16;
        crossed[2].y = 0.17;
        assert_eq!(head(&p, &[crossed], [0.5, 0.5], 1.0, &mask), None);
        p[1].confidence = 0.1;
        assert_eq!(head(&p, &[], [0.5, 0.5], 1.0, &mask), None);
    }
}
