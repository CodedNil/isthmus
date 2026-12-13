//! Compact recurrent encoder shared by location, identity, posture and fusion heads.
use super::{Example, INPUT, STEPS, Sequence};
use crate::protocol::{
    calibration::{NeuralTrack, Person},
    tracks::Sensor,
};
use glam::{Vec2, vec2};
use std::array;
use tokio::time::Instant;

pub(super) const HIDDEN: usize = 48;
const OUTPUT: usize = 9;
const FUSION: usize = HIDDEN + 5;
const LINK: usize = HIDDEN + 8;
const PLAN_SCALE: Vec2 = vec2(6.0, 4.0);

pub(in crate::server) type Embedding = [f32; HIDDEN];

#[derive(Clone, Copy)]
pub(in crate::server) struct Signature {
    pub(super) sensor: Sensor,
    pub(super) id: u32,
    pub(in crate::server) seen: Instant,
    pub(in crate::server) position: Vec2,
    pub(super) height: Option<Vec2>,
    pub(super) state: Embedding,
    pub(super) elapsed: f32,
    pub(super) uncertainty: f32,
}

#[derive(Clone)]
pub(super) struct Network {
    alignment: [Vec2; 3],
    input: [[[f32; INPUT]; HIDDEN]; 3],
    recurrent: [[f32; HIDDEN]; HIDDEN],
    bias: Embedding,
    output: [[f32; HIDDEN]; OUTPUT],
    output_bias: [f32; OUTPUT],
    link: [f32; LINK],
    link_bias: f32,
    presence: bool,
    postures: [bool; 3],
    facing: bool,
    fusion: [f32; FUSION],
    motion: [[f32; HIDDEN + 1]; 2],
}

impl Network {
    pub(super) fn new(presence: bool, postures: [bool; 3], facing: bool) -> Self {
        let mut seed = 197u32;
        let mut random = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / 16_777_216.0 - 0.5
        };
        Self {
            input: array::from_fn(|_| array::from_fn(|_| array::from_fn(|_| random() * 0.38))),
            recurrent: array::from_fn(|i| array::from_fn(|j| if i == j { 0.64 } else { 0.0 })),
            bias: [0.0; HIDDEN],
            output: [[0.0; HIDDEN]; OUTPUT].map(|row| row.map(|_| random() * 0.12)),
            output_bias: array::from_fn(|i| if i == 2 { -0.5 } else { 0.0 }),
            link: [0.0; LINK],
            link_bias: 0.0,
            presence,
            postures,
            facing,
            alignment: [Vec2::ZERO; 3],
            fusion: [0.0; FUSION],
            motion: [[0.0; HIDDEN + 1]; 2],
        }
    }

    // Average the supervised weights before fitting association and fusion.
    pub(super) fn blend_encoder(&mut self, other: &Self, fraction: f32) {
        fn blend<const N: usize>(into: &mut [f32; N], from: &[f32; N], fraction: f32) {
            for (a, b) in into.iter_mut().zip(from) {
                *a += fraction * (b - *a);
            }
        }
        for (a, b) in self.input.iter_mut().flatten().zip(other.input.iter().flatten()) {
            blend(a, b, fraction);
        }
        for (a, b) in self.recurrent.iter_mut().zip(&other.recurrent) {
            blend(a, b, fraction);
        }
        for (a, b) in self.output.iter_mut().zip(&other.output) {
            blend(a, b, fraction);
        }
        blend(&mut self.bias, &other.bias, fraction);
        blend(&mut self.output_bias, &other.output_bias, fraction);
    }

    fn encode(&self, input: &Sequence) -> [Embedding; STEPS + 1] {
        let mut states = [[0.0; HIDDEN]; STEPS + 1];
        for (step, row) in input.steps[..input.len].iter().enumerate() {
            let previous = states[step];
            states[step + 1] = array::from_fn(|index| {
                (dot(&self.input[input.sensor as usize][index], row)
                    + dot(&self.recurrent[index], &previous)
                    + self.bias[index])
                    .tanh()
            });
        }
        states
    }

    fn decode(&self, state: &Embedding) -> [f32; OUTPUT] {
        array::from_fn(|index| dot(&self.output[index], state) + self.output_bias[index])
    }

    pub(super) fn predict(&self, input: &Sequence) -> (NeuralTrack, Embedding) {
        let state = self.encode(input)[input.len];
        let mut track = self.readout(&state);
        track.position += self.alignment[input.sensor as usize];
        (track, state)
    }

    fn readout(&self, state: &Embedding) -> NeuralTrack {
        let output = self.decode(state);
        let bearing = vec2(output[7], output[8]);
        let position = PLAN_SCALE * vec2(output[0], output[1]);
        NeuralTrack {
            position,
            uncertainty: output[2].clamp(-1.9, 0.7).exp(),
            presence: self.presence.then(|| sigmoid(output[3])),
            posture: probabilities([output[4], output[5], output[6]], self.postures),
            facing: (self.facing && bearing.length_squared() >= 0.55 * 0.55).then(|| bearing.normalize()),
        }
    }

    fn supervised_gradient(&self, output: [f32; OUTPUT], target: Option<Person>) -> [f32; OUTPUT] {
        let mut gradient = [0.0; OUTPUT];
        if let Some(person) = target {
            let label = person.label;
            let position = PLAN_SCALE * vec2(output[0], output[1]);
            let error = position - label.position;
            let scale = output[2].clamp(-1.9, 0.7);
            let derivative = 0.22 * (-scale).exp().min(2.0) * error.clamp_length_max(1.25) * PLAN_SCALE;
            [gradient[0], gradient[1]] = derivative.to_array();
            gradient[2] = scale_error(output[2], error);
            let probabilities = probabilities([output[4], output[5], output[6]], self.postures);
            for (index, probability) in probabilities.into_iter().enumerate() {
                if let Some(probability) = probability {
                    gradient[4 + index] = probability - f32::from(index == label.posture as usize);
                }
            }
            if self.facing {
                let bearing = vec2(output[7], output[8]);
                // Undirected labels weakly discourage a confident heading where none was taught.
                let error = person.facing.map_or(bearing * 0.20, |facing| bearing - facing);
                [gradient[7], gradient[8]] = error.to_array();
            }
        }
        if self.presence {
            gradient[3] = sigmoid(output[3]) - f32::from(target.is_some());
        }
        gradient.map(|value| value.clamp(-2.0, 2.0))
    }

    fn backpropagate(&self, gradient: [f32; OUTPUT]) -> Embedding {
        array::from_fn(|i| self.output.iter().zip(gradient).map(|(row, error)| row[i] * error).sum())
    }

    pub(super) fn train(&mut self, example: &Example, rate: f32) {
        let states = self.encode(&example.input);
        let last = states[example.input.len];
        let gradient = self.supervised_gradient(self.decode(&last), example.target);
        let rate = rate * example.weight;
        let mut back = self.backpropagate(gradient);

        let mut steps = [[0.0; HIDDEN]; STEPS];
        for index in (0..example.input.len).rev() {
            let state = states[index + 1];
            let error: Embedding = array::from_fn(|i| (back[i] * (1.0 - state[i] * state[i])).clamp(-2.0, 2.0));
            steps[index] = error;
            back = array::from_fn(|i| self.recurrent.iter().zip(error).map(|(row, error)| row[i] * error).sum());
        }
        for index in 0..example.input.len {
            for (unit, error) in steps[index].into_iter().enumerate() {
                let delta = rate * error;
                self.bias[unit] -= delta;
                update(&mut self.input[example.input.sensor as usize][unit], &example.input.steps[index], delta);
                update(&mut self.recurrent[unit], &states[index], delta);
            }
        }
        for ((weights, bias), error) in self.output.iter_mut().zip(&mut self.output_bias).zip(gradient) {
            *bias -= rate * error;
            update(weights, &last, rate * error);
        }
    }

    pub(super) fn adjust(&mut self, sensor: Sensor, offset: Vec2, reliability: f32) {
        let i = sensor as usize;
        self.alignment[i] = offset.clamp_length_max(0.12);
        self.fusion[HIDDEN + i] += reliability.clamp(-0.25, 0.25);
    }

    fn fusion_features(source: &Signature, now: Instant) -> [f32; FUSION] {
        let mut features = [0.0; FUSION];
        features[..HIDDEN].copy_from_slice(&source.state);
        features[HIDDEN + source.sensor as usize] = 1.0;
        features[HIDDEN + 3] = now.saturating_duration_since(source.seen).as_secs_f32().min(2.0);
        features[HIDDEN + 4] = source.uncertainty;
        features
    }

    pub(super) fn attention(&self, sources: &[Signature]) -> (Embedding, [f32; 3], Signature) {
        let latest = *sources.iter().max_by_key(|source| source.seen).expect("a sensor report");
        let mut weights = [0.0; 3];
        for (weight, source) in weights.iter_mut().zip(sources) {
            *weight = dot(&self.fusion, &Self::fusion_features(source, latest.seen)).clamp(-8.0, 8.0).exp();
        }
        let sum: f32 = weights.iter().sum();
        for weight in &mut weights {
            *weight /= sum;
        }
        let mut fused = [0.0; HIDDEN];
        for (source, weight) in sources.iter().zip(weights) {
            for (value, state) in fused.iter_mut().zip(source.state) {
                *value += weight * state;
            }
        }
        (fused, weights, latest)
    }

    fn motion_features(state: &Embedding) -> [f32; HIDDEN + 1] {
        array::from_fn(|index| state.get(index).copied().unwrap_or(1.0))
    }

    pub(super) fn train_motion(&mut self, state: &Embedding, elapsed: f32, displacement: Vec2, rate: f32) {
        // Learn the displacement between the report and the query so that the
        // normal position readout stays anchored to the report.
        let features = Self::motion_features(state);
        for (weights, target) in self.motion.iter_mut().zip(displacement.to_array()) {
            let error = (dot(weights, &features) * elapsed - target).clamp(-0.5, 0.5);
            update(weights, &features, rate * error * elapsed);
        }
    }

    pub(super) fn fuse(&self, sources: &[Signature]) -> (NeuralTrack, Signature) {
        let (state, weights, latest) = self.attention(sources);
        let mut track = self.readout(&state);
        for (source, weight) in sources.iter().zip(weights) {
            track.position += self.alignment[source.sensor as usize] * weight;
        }
        // Identity compares report positions, before extrapolation to the query time.
        let memory =
            Signature { state, position: track.position, uncertainty: track.uncertainty, elapsed: 0.0, ..latest };
        for (source, weight) in sources.iter().zip(weights) {
            if source.elapsed > 0.0 {
                let features = Self::motion_features(&source.state);
                let displacement = Vec2::from_array(self.motion.each_ref().map(|row| dot(row, &features)));
                track.position += displacement * (weight * source.elapsed);
            }
        }
        (track, memory)
    }

    pub(super) fn train_fusion(&mut self, sources: &[Signature], target: Person, rate: f32) {
        let (fused, weights, latest) = self.attention(sources);
        let gradient = self.backpropagate(self.supervised_gradient(self.decode(&fused), Some(target)));
        for (source, weight) in sources.iter().zip(weights) {
            let delta: f32 = source
                .state
                .iter()
                .zip(fused)
                .zip(gradient)
                .map(|((&state, fused), gradient)| gradient * (state - fused))
                .sum();
            let error = rate * weight * delta.clamp(-2.0, 2.0);
            update(&mut self.fusion, &Self::fusion_features(source, latest.seen), error);
        }
    }

    fn link_input(a: Signature, b: Signature) -> [f32; LINK] {
        let distance = a.position.distance(b.position).min(6.0);
        let elapsed = b.seen.saturating_duration_since(a.seen).as_secs_f32().min(2.2);
        let same_sensor = a.sensor == b.sensor;
        let height = a.height.zip(b.height);
        let mut features = [0.0; LINK];
        features[..8].copy_from_slice(&[
            f32::from(same_sensor),
            f32::from(same_sensor && a.id == b.id),
            elapsed / 2.2,
            distance / 3.0,
            distance * distance / 9.0,
            distance / elapsed.max(0.35) / 6.0,
            f32::from(height.is_some()),
            height.map_or(0.0, |(left, right)| left.distance(right).min(2.0) / 2.0),
        ]);
        for (out, (left, right)) in features[8..].iter_mut().zip(a.state.into_iter().zip(b.state)) {
            *out = (left - right).abs() * 0.5;
        }
        features
    }

    pub(super) fn association(&self, a: Signature, b: Signature) -> f32 {
        dot(&self.link, &Self::link_input(a, b)) + self.link_bias
    }

    pub(super) fn train_link(&mut self, a: Signature, b: Signature, same: bool, rate: f32) {
        let features = Self::link_input(a, b);
        let error = rate * (sigmoid(dot(&self.link, &features) + self.link_bias) - f32::from(same));
        self.link_bias -= error;
        update(&mut self.link, &features, error);
    }
}

fn scale_error(log_scale: f32, difference: Vec2) -> f32 {
    if (-1.9..=0.7).contains(&log_scale) {
        0.15 * (2.0 - (-2.0 * log_scale).exp() * difference.length_squared().min(4.0))
    } else {
        0.0
    }
}

fn update<const N: usize>(weights: &mut [f32; N], features: &[f32; N], delta: f32) {
    for (weight, feature) in weights.iter_mut().zip(features) {
        *weight -= delta * feature;
    }
}

fn dot<const N: usize>(a: &[f32; N], b: &[f32; N]) -> f32 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}

pub(super) fn sigmoid(value: f32) -> f32 {
    1.0 / (1.0 + (-value).exp())
}

fn probabilities(values: [f32; 3], known: [bool; 3]) -> [Option<f32>; 3] {
    let count = known.iter().filter(|&&known| known).count();
    if count == 0 {
        return [None; 3];
    }
    // A single labelled posture competes with an unknown pose until the model learns it.
    let maximum = values
        .into_iter()
        .zip(known)
        .filter(|(_, known)| *known)
        .map(|(value, _)| value)
        .fold(if count == 1 { 0.0 } else { f32::NEG_INFINITY }, f32::max);
    let weights: [f32; 3] = array::from_fn(|i| if known[i] { (values[i] - maximum).exp() } else { 0.0 });
    let sum = weights.iter().sum::<f32>() + if count == 1 { (-maximum).exp() } else { 0.0 };
    array::from_fn(|i| known[i].then_some(weights[i] / sum))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::calibration::{Label, Posture};

    #[test]
    fn fusion_learns_to_favor_the_sensor_that_matches_the_label() {
        let mut model = Network::new(false, [false; 3], false);
        let seen = Instant::now();
        let sources = [Sensor::Kitchen, Sensor::Lounge].map(|sensor| {
            let state = [if sensor == Sensor::Kitchen { -1.0 } else { 1.0 }; HIDDEN];
            Signature {
                sensor,
                id: 0,
                seen,
                position: model.readout(&state).position,
                height: None,
                state,
                elapsed: 0.0,
                uncertainty: 0.5,
            }
        });
        let target = sources[1].position;
        let before = model.fuse(&sources).0.position.distance(target);
        let label = Person { label: Label { position: target, posture: Posture::Standing }, facing: None };
        for _ in 0..160 {
            model.train_fusion(&sources, label, 0.08);
        }
        let after = model.fuse(&sources).0.position.distance(target);
        assert!(after < before * 0.5, "{before:.3} to {after:.3}");
    }
}
