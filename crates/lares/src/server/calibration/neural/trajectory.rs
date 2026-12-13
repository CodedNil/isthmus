//! A shared trajectory decoder over time-ordered, independently encoded radar views.
//! The supervised encoder remains responsible for absolute coordinates and identity.
use super::{
    Network, RoomId, Signature,
    network::{HIDDEN, sigmoid},
};
use glam::{Vec2, vec2};
use std::f32::consts::FRAC_PI_4;

const WIDTH: usize = HIDDEN + 16;
const UNITS: usize = 80;
const OUTPUT: usize = 9;
type Row = [f32; WIDTH];

#[derive(Clone)]
struct Dense {
    rows: Vec<Vec<f32>>,
}

impl Dense {
    fn new(input: usize, output: usize, seed: &mut u32) -> Self {
        let scale = (6. / (input + output) as f32).sqrt();
        let rows = (0..output)
            .map(|_| {
                (0..=input)
                    .map(|i| {
                        *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        if i == input { 0. } else { scale * ((*seed >> 8) as f32 / 8_388_608. - 1.) }
                    })
                    .collect()
            })
            .collect();
        Self { rows }
    }

    fn forward(&self, x: &[f32]) -> Vec<f32> {
        self.rows.iter().map(|w| w[x.len()] + w.iter().zip(x).map(|(w, v)| w * v).sum::<f32>()).collect()
    }

    fn backward(&mut self, x: &[f32], grad: &[f32], rate: f32) -> Vec<f32> {
        let mut dx = vec![0.; x.len()];
        for (w, &g) in self.rows.iter_mut().zip(grad) {
            let step = rate * g.clamp(-1., 1.);
            for ((weight, out), v) in w.iter_mut().zip(&mut dx).zip(x) {
                *out += *weight * g;
                *weight -= step * v;
            }
            w[x.len()] -= step;
        }
        dx
    }
}

#[derive(Clone)]
struct Gru {
    gates: Dense,
    candidate: Dense,
    width: usize,
}
struct Step {
    input: Vec<f32>,
    masked: Vec<f32>,
    gates: Vec<f32>,
    value: Vec<f32>,
}

impl Gru {
    fn new(input: usize, width: usize, seed: &mut u32) -> Self {
        Self {
            gates: Dense::new(input + width, 2 * width, seed),
            candidate: Dense::new(input + width, width, seed),
            width,
        }
    }

    fn step(&self, x: &[f32], state: &mut [f32]) -> Step {
        let input = [x, &*state].concat();
        let mut gates = self.gates.forward(&input);
        for v in &mut gates {
            *v = sigmoid(*v);
        }
        let mut masked = input.clone();
        for (s, r) in masked[x.len()..].iter_mut().zip(&gates) {
            *s *= r;
        }
        let mut value = self.candidate.forward(&masked);
        for ((s, v), z) in state.iter_mut().zip(&mut value).zip(&gates[self.width..]) {
            *v = v.tanh();
            *s += z * (*v - *s);
        }
        Step { input, masked, gates, value }
    }

    fn backward(&mut self, step: &Step, grad: &[f32], rate: f32) -> Vec<f32> {
        let n = self.width;
        let split = step.input.len() - n;
        let old = &step.input[split..];
        let (r, z) = step.gates.split_at(n);
        let mut dg = vec![0.; n * 2];
        let mut dv = vec![0.; n];
        for i in 0..n {
            dv[i] = grad[i] * z[i] * (1. - step.value[i].powi(2));
            dg[n + i] = grad[i] * (step.value[i] - old[i]) * z[i] * (1. - z[i]);
        }
        let mut dx = self.candidate.backward(&step.masked, &dv, rate);
        for i in 0..n {
            dg[i] = dx[split + i] * old[i] * r[i] * (1. - r[i]);
            dx[split + i] = dx[split + i] * r[i] + grad[i] * (1. - z[i]);
        }
        for (d, g) in dx.iter_mut().zip(self.gates.backward(&step.input, &dg, rate)) {
            *d += g;
        }
        dx.split_off(split)
    }
}

#[derive(Clone)]
pub(super) struct Decoder {
    coexist: Dense,
    gru: Gru,
    output: Dense,
}

pub(super) struct Sample {
    rows: Vec<Row>,
    future: Vec<(f32, Vec2)>,
    real: bool,
    correction: Vec2,
}

fn rows(network: &Network, sources: &[Signature]) -> Vec<Row> {
    let (_, weights, latest) = network.attention(sources);
    let mut order: Vec<_> = sources.iter().zip(weights).collect();
    order.sort_by_key(|(s, _)| s.seen);
    order
        .into_iter()
        .map(|(s, weight)| {
            let mut row = [0.; WIDTH];
            row[..HIDDEN].copy_from_slice(&s.state);
            let context = &mut row[HIDDEN..];
            context[s.sensor as usize] = 1.;
            context[3] = latest.seen.duration_since(s.seen).as_secs_f32();
            context[4] = weight;
            context[5] = s.uncertainty;
            context[6] = s.position.x / 6.;
            context[7] = s.position.y / 4.;
            let point = RoomId::plan_origin() + s.position * vec2(1., -1.);

            for (i, v) in context[8..].iter_mut().enumerate() {
                let neighbor = point + Vec2::from_angle(i as f32 * FRAC_PI_4) * 0.55;
                *v = RoomId::surroundings(point, neighbor);
            }
            row
        })
        .collect()
}

impl Sample {
    pub(super) fn new(
        network: &Network,
        sources: &[Signature],
        future: Vec<(f32, Vec2)>,
        real: bool,
        correction: Vec2,
    ) -> Self {
        Self { rows: rows(network, sources), future, real, correction }
    }
}

impl Decoder {
    fn run(&self, rows: &[Row]) -> (Vec<f32>, Vec<Step>) {
        let mut state = vec![0.; UNITS];
        let steps = rows.iter().map(|row| self.gru.step(row, &mut state)).collect();
        (state, steps)
    }

    fn train(&mut self, sample: &Sample, epoch: usize, index: usize, rate: f32) {
        let mut inputs = sample.rows.clone();
        // Simulate lost views, delayed frames and coordinate noise. The ID
        // itself is never an input, so arbitrary reassignment is harmless.
        if (index + epoch).is_multiple_of(4) && inputs.len() > 1 {
            inputs.remove(0);
        }
        if (index + epoch).is_multiple_of(3) {
            let noise = Vec2::from_angle((index + epoch * 7) as f32) * 0.06;
            for row in &mut inputs {
                row[HIDDEN + 3] += 0.08;
                row[HIDDEN + 6] += noise.x / 6.;
                row[HIDDEN + 7] += noise.y / 4.;
            }
        }
        let (state, tape) = self.run(&inputs);
        let y = self.output.forward(&state);
        let mut g = [0.; OUTPUT];
        g[6] = (sigmoid(y[6]) - f32::from(sample.real)) * if sample.real { 0.2 } else { 1.2 };
        let velocity = vec2(y[0], y[1]);
        let acceleration = vec2(y[2], y[3]);
        let mut still = true;
        if sample.real {
            let diff = (vec2(y[7], y[8]) - sample.correction).clamp_length_max(0.6);
            g[7] = diff.x;
            g[8] = diff.y;
        }
        for &(t, target) in &sample.future {
            let a = 0.5 * t * t;
            let error = velocity * t + acceleration * a - target;
            let grad = error.clamp_length_max(0.65) / sample.future.len() as f32;
            g[0] += grad.x * t;
            g[1] += grad.y * t;
            g[2] += grad.x * a;
            g[3] += grad.y * a;
            g[5] += (y[5] - error.length()).clamp(-1., 1.) * 0.1 / sample.future.len() as f32;
            still &= target.length() < 0.12;
        }
        if !sample.future.is_empty() {
            g[4] = 0.2 * (sigmoid(y[4]) - f32::from(still));
        }
        let mut gradient = self.output.backward(&state, &g, rate);
        for step in tape.iter().rev() {
            gradient = self.gru.backward(step, &gradient, rate);
        }
    }

    pub(super) fn fit(samples: &[Sample], pairs: &[(Signature, Signature, bool)]) -> Self {
        let mut seed = 83;
        let mut model = Self {
            gru: Gru::new(WIDTH, UNITS, &mut seed),
            output: Dense::new(UNITS, OUTPUT, &mut seed),
            coexist: Dense { rows: vec![vec![0.; 2 * HIDDEN + 5]] },
        };
        let mut order: Vec<_> = (0..samples.len()).collect();
        let mut shuffle = 29;
        for epoch in 0..140 {
            super::training::shuffle(&mut order, &mut shuffle);
            for &index in &order {
                model.train(&samples[index], epoch, index, 0.018 / (1. + epoch as f32 * 0.03));
            }
        }
        for _ in 0..60 {
            for (a, b, real) in pairs {
                let x = Self::pair(a, b);
                let p = sigmoid(model.coexist.forward(&x)[0]);
                model.coexist.backward(&x, &[p - f32::from(*real)], 0.03);
            }
        }
        model
    }

    fn pair(a: &Signature, b: &Signature) -> Vec<f32> {
        let mut features = [a.state.as_slice(), b.state.as_slice()].concat();
        let d = a.position.distance(b.position);
        features.extend([
            d.min(5.) / 2.,
            a.uncertainty,
            b.uncertainty,
            a.height.zip(b.height).map_or(0., |(x, y)| x.distance(y)),
        ]);
        features
    }

    pub(super) fn reflection(&self, a: &Signature, b: &Signature) -> bool {
        let score = |x, y| self.coexist.forward(&Self::pair(x, y))[0];
        let own = score(a, b);
        own < 0. && score(b, a) - own > 1.
    }

    pub(super) fn predict(&self, network: &Network, sources: &[Signature]) -> Forecast {
        let (state, _) = self.run(&rows(network, sources));
        let y = self.output.forward(&state);
        Forecast {
            velocity: vec2(y[0], y[1]).clamp_length_max(2.5),
            acceleration: vec2(y[2], y[3]).clamp_length_max(2.),
            moving: sigmoid(-y[4]),
            error: y[5].clamp(0., 1.),
            real: sigmoid(y[6]),
            correction: vec2(y[7], y[8]).clamp_length_max(0.45),
        }
    }
}

/// Continuous displacement relative to the last confirmed measurement.
#[derive(Clone, Copy)]
pub(in crate::server) struct Forecast {
    velocity: Vec2,
    acceleration: Vec2,
    moving: f32,
    correction: Vec2,
    error: f32,
    pub real: f32,
}

impl Forecast {
    pub(in crate::server) fn query(self, age: f32, prior: Vec2) -> (Vec2, f32) {
        // Compensate for latency in the measured path. Never integrate a
        // previous query or extrapolate beyond the labelled two-second horizon.
        let h = (age + 0.2 + 0.2 * age.min(1.)).min(2.);
        let path = (self.velocity + self.acceleration * (0.5 * h)) * h * self.moving;
        let delta = self.correction * self.moving + prior.clamp_length_max(2.5 * age).lerp(path, 0.85);
        (delta, age * self.error)
    }
}
