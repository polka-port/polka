//! A drive: the player sits at the wheel of the nearest car and the car is taken along a fixed road at the speed the road
//! names, so that every run sees the same stretch of the world go by at the same pace. The frames of the drive are counted.
//!
//! Ported from PengVIn, GPL-3, crates/pengvin-runtime/src/route/rush_hour.rs: the highway's points, the curve through them
//! (`road`), the velocity that brings the car back to the road (`pursue`) and the steering by angular velocity (`drive`).

use std::f32::consts::{PI, TAU};

use super::world::{Ped, World};

/// A place on the road at a time: where, and how fast along x and y there (m/s).
#[derive(Clone, Copy)]
pub(super) struct Point {
    time: f32,
    at: [f32; 3],
    velocity: [f32; 2],
}

const fn point(time: f32, x: f32, y: f32, z: f32, vx: f32, vy: f32) -> Point {
    Point { time, at: [x, y, z], velocity: [vx, vy] }
}

/// From downtown onto the elevated highway and south along it: 3.2 km in 47 s, up to 340 km/h.
const HIGHWAY: &[Point] = &[
    point(105.4, -446.95, -248.2, 2.4, 0., 0.),
    point(106.9, -443.4, -262., 2.5, 1.55, -15.28),
    point(108.32, -442.6, -289., 2.6, 0.47, -19.91),
    point(109.71, -442.75, -312.1, 2.6, -2.03, -11.93),
    point(110.51, -446.1, -319.2, 2.6, -6.62, -6.28),
    point(111.38, -454.3, -322.8, 2.6, -12.08, -2.19),
    point(113.08, -484., -322.9, 2.2, -23.36, 0.77),
    point(113.98, -507., -323.6, 2.4, -26.57, -3.61),
    point(115.02, -535., -329.4, 2.6, -27.83, -4.73),
    point(115.62, -552., -331.2, 2.6, -28.49, -1.65),
    point(116.22, -569., -332.1, 2.7, -28.21, -2.17),
    point(117.34, -601., -336.8, 3.3, -29.44, -5.48),
    point(118.35, -632., -342.1, 6.6, -31.95, -4.28),
    point(119.49, -670., -345.4, 11.9, -34.67, -2.04),
    point(120.41, -703., -347., 15.2, -37.23, -1.41),
    point(121.17, -732., -347., 16.9, -38.77, 2.53),
    point(121.91, -761., -344., 18.8, -39.74, 3.55),
    point(122.58, -788., -341.7, 20.5, -40.81, 5.48),
    point(123.24, -815., -336., 22.5, -40.66, 10.78),
    point(124.2, -853., -325.3, 27.6, -38.29, 10.22),
    point(125.09, -886., -319.2, 31., -36.04, 2.17),
    point(125.78, -910., -320.7, 33.1, -32.94, -6.22),
    point(126.64, -936., -330.1, 33.9, -27.83, -15.67),
    point(127.53, -958.4, -348., 33.8, -22.02, -24.06),
    point(128.49, -975.7, -375., 33.7, -13.95, -32.54),
    point(129.69, -989., -420., 33.2, -10.55, -41.47),
    point(130.85, -1004., -471., 31.6, -15.97, -46.06),
    point(131.97, -1026.8, -524., 30.2, -25.55, -48.19),
    point(132.78, -1050., -564., 29.9, -30.47, -51.43),
    point(134.15, -1091.7, -642., 29.9, -29.42, -63.04),
    point(135.42, -1129., -729., 26.7, -31.13, -73.23),
    point(136.11, -1151.2, -781., 23.3, -32.32, -77.48),
    point(137.77, -1203., -916., 14.3, -30.81, -83.99),
    point(139.16, -1246., -1034., 11.1, -30.93, -85.45),
    point(140.85, -1298.5, -1179., 8.9, -31.52, -86.21),
    point(141.96, -1333.5, -1275., 10.1, -31.04, -86.71),
    point(143.41, -1377.2, -1401., 11.2, -29.62, -87.04),
    point(144.27, -1402.1, -1476., 10.5, -27.7, -87.5),
    point(145.14, -1426.1, -1552., 10.4, -29.21, -86.66),
    point(146.01, -1453.5, -1627., 10.9, -32.71, -86.56),
    point(146.86, -1481.13, -1701., 11.8, -31.95, -86.92),
    point(147.52, -1501.39, -1758., 10.6, -28.9, -85.84),
    point(148.18, -1518.52, -1815., 10.1, -22.43, -87.89),
    point(148.76, -1529.38, -1867., 10.1, -14.94, -90.96),
    point(149.23, -1534.91, -1910., 10.1, -8.56, -91.88),
    point(150.42, -1537.78, -2020., 10.1, 1.67, -92.93),
    point(151.33, -1536., -2105., 11.1, 0.99, -94.02),
    point(152.15, -1536., -2182., 14.1, 0., -93.),
];

/// The road of a name. (One so far; a scene goes to its beginning with `go` before it drives.)
pub(super) fn route(name: &str) -> Option<&'static [Point]> {
    (name == "highway").then_some(HIGHWAY)
}

/// Where the road is at `t`, and how fast: a cubic through two points and their velocities.
fn road(route: &[Point], t: f32) -> Point {
    let k = route.partition_point(|p| p.time < t).clamp(1, route.len() - 1);
    let (a, b) = (route[k - 1], route[k]);
    let seconds = b.time - a.time;
    let s = ((t - a.time) / seconds).clamp(0., 1.);
    let mut point = a;
    for i in 0..2 {
        let d = b.at[i] - a.at[i];
        let u = seconds * a.velocity[i];
        let v = seconds * b.velocity[i];
        let c = 3. * d - 2. * u - v;
        let e = u + v - 2. * d;
        point.at[i] += s * (u + s * (c + s * e));
        point.velocity[i] = (u + s * (2. * c + s * 3. * e)) / seconds;
    }
    point.at[2] += s * (b.at[2] - a.at[2]);
    point
}

/// The velocity that takes the car back to the road: the road's own, plus 3 m/s for each metre the car is off it, up to 20.
fn pursue([dx, dy]: [f32; 2], [vx, vy]: [f32; 2]) -> [f32; 2] {
    let most = (100. - vx.hypot(vy)).clamp(8., 20.);
    let (dx, dy) = (dx * 3., dy * 3.);
    let correction = 1. / (dx.hypot(dy) / most).max(1.);
    [vx + dx * correction, vy + dy * correction]
}

fn turn(radians: f32) -> f32 {
    (radians + PI).rem_euclid(TAU) - PI
}

enum Phase {
    /// A car is looked for near the player, since then.
    Looking(u128),
    /// The player was put at the wheel then.
    Seated(u128),
    /// The road's clock began then.
    Going(u128),
}

pub(super) struct Drive {
    name: String,
    route: &'static [Point],
    ms: fn() -> u128,
    phase: Phase,
    car: Ped,
    /// The farthest the car was from the road, in metres, and the ticks of the drive.
    off: f32,
    ticks: u32,
    asked: bool,
}

/// So long a car is looked for, and so long the player has to be at the wheel before the road's clock begins.
const LOOK_MS: u128 = 30_000;
/// The car: the Grotti Itali RSX of the trainer's list.
const CAR: u64 = 0xfc18_ef4c_ce88_602d;
const SETTLE_MS: u128 = 2_500;
impl Drive {
    pub(super) fn new(name: String, ms: fn() -> u128) -> Drive {
        let route = route(&name).unwrap_or(HIGHWAY);
        Drive { name, route, ms, phase: Phase::Looking(ms()), car: [0, 0], off: 0., ticks: 0, asked: false }
    }

    /// `None` while it goes on.
    pub(super) fn tick(&mut self, frame: u32, world: &dyn World) -> Option<Result<(), String>> {
        let now = (self.ms)();
        let player = world.player();
        match self.phase {
            Phase::Looking(since) => {
                // The trainer's own spawn makes the car in front of the player and seats them, as the title's spawn does.
                if !self.asked {
                    self.asked = true;
                    // The car takes no harm, is mended as it goes and keeps running; nor does the player.
                    for switch in ["invincible_vehicle", "auto_repair", "invincible"] {
                        if let Some(i) = crate::trainer::action_index(switch) {
                            crate::trainer::set_on(i, true);
                        }
                    }
                    crate::trainer::spawn_vehicle(CAR);
                    tracing::info!("scene: drive {}: a car is asked of the trainer (model key {CAR:#x}), title frame {frame}", self.name);
                    return None;
                }
                let waited = now.saturating_sub(since);
                if waited < 1500 || crate::trainer::spawn_stage().is_some() {
                    if waited > LOOK_MS {
                        return Some(Err(format!("drive {}: the car was not made in {} s; the trainer says: {}", self.name, LOOK_MS / 1000, crate::trainer::last())));
                    }
                    return None;
                }
                let at = world.coords(player);
                let nearest = world
                    .nearby_vehicles(player)
                    .into_iter()
                    .map(|car| {
                        let c = world.coords(car);
                        ((c[0] - at[0]).hypot(c[1] - at[1]), car)
                    })
                    .min_by(|a, b| a.0.total_cmp(&b.0));
                match nearest {
                    Some((metres, car)) if metres < 12. => {
                        tracing::info!("scene: drive {}: the car is {metres:.1} m from the player and taken, title frame {frame}", self.name);
                        world.invincible(player, true);
                        world.invincible(car, true);
                        if metres > 2.5 {
                            world.seat(player, car);
                        }
                        self.car = car;
                        self.phase = Phase::Seated(now);
                    }
                    _ if waited > LOOK_MS => {
                        return Some(Err(format!("drive {}: no car within 12 m of the player after {} s; the trainer says: {}", self.name, LOOK_MS / 1000, crate::trainer::last())));
                    }
                    _ => {}
                }
                None
            }
            Phase::Seated(since) => {
                if now.saturating_sub(since) < SETTLE_MS {
                    return None;
                }
                let (p, c) = (world.coords(player), world.coords(self.car));
                let apart = (p[0] - c[0]).hypot(p[1] - c[1]);
                if apart > 4. {
                    return Some(Err(format!("drive {}: the player is {apart:.1} m from the car, not at its wheel", self.name)));
                }
                tracing::info!("scene: drive {}: at the wheel at x={:.1} y={:.1} z={:.1}, the road begins, title frame {frame}", self.name, c[0], c[1], c[2]);
                self.phase = Phase::Going(now);
                None
            }
            Phase::Going(since) => {
                let (first, last) = (self.route[0].time, self.route[self.route.len() - 1].time);
                let t = first + now.saturating_sub(since) as f32 / 1000.;
                let at = world.coords(self.car);
                if t >= last {
                    world.drive_at(self.car, 0., 0.);
                    world.turn_at(self.car, 0.);
                    let ms = (last - first) * 1000.;
                    let mut times = super::latest(&crate::render::frames::last_minute(), ms);
                    let long: f32 = times.iter().sum();
                    let frames = times.len();
                    times.sort_by(|a, b| b.total_cmp(a));
                    let slowest = times.first().copied().unwrap_or(0.);
                    let low = &times[..(frames / 100).max(1).min(frames)];
                    let low_ms = low.iter().sum::<f32>() / low.len().max(1) as f32;
                    tracing::info!(
                        "scene: drive {}: {frames} frames in {long:.0} ms, {:.1} a second; the slowest frame {slowest:.1} ms, the slowest hundredth {:.1} a second; {} over 50 ms; the car was at most {:.1} m off the road; it ends at x={:.1} y={:.1} z={:.1}, title frame {frame}",
                        self.name,
                        1000. * frames as f32 / long.max(1.),
                        1000. / low_ms.max(0.001),
                        times.iter().filter(|&&t| t > 50.).count(),
                        self.off,
                        at[0],
                        at[1],
                        at[2],
                    );
                    return Some(Ok(()));
                }
                let goal = road(self.route, t);
                let off = [goal.at[0] - at[0], goal.at[1] - at[1]];
                self.off = self.off.max(off[0].hypot(off[1]));
                if off[0].hypot(off[1]) > 150. {
                    return Some(Err(format!("drive {}: the car is {:.0} m off the road at second {:.1}", self.name, off[0].hypot(off[1]), t - first)));
                }
                let [x, y] = pursue(off, goal.velocity);
                let [nx, ny] = road(self.route, t + 0.12).velocity;
                if nx.hypot(ny) > 0.5 {
                    let yaw = turn((-nx).atan2(ny) - world.heading(self.car));
                    world.turn_at(self.car, (yaw * 9.).clamp(-1.6, 1.6));
                }
                world.drive_at(self.car, x, y);
                self.ticks += 1;
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_road_goes_through_its_points_at_their_speeds() {
        for p in HIGHWAY {
            let r = road(HIGHWAY, p.time);
            assert!((r.at[0] - p.at[0]).abs() < 0.01 && (r.at[1] - p.at[1]).abs() < 0.01, "at {}", p.time);
        }
        let fast = road(HIGHWAY, 151.0).velocity;
        assert!(fast[0].hypot(fast[1]) > 90.);
    }

    #[test]
    fn a_car_off_the_road_is_brought_back_but_no_faster_than_twenty_more() {
        assert_eq!(pursue([0., 0.], [30., 0.]), [30., 0.]);
        let [x, _] = pursue([100., 0.], [30., 0.]);
        assert!((x - 50.).abs() < 0.01);
    }
}
