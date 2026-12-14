//! Game sound effects from a synthesizer, in the style of sfxr: no model, no
//! AI, instant. Each kind of sound has a recipe (wave shape, pitch slide,
//! envelope...) and the seed varies it, so every coin or jump can be a little
//! different while staying the same family. Output: 44.1 kHz 16-bit mono WAV.

use anyhow::{bail, Result};

pub const KINDS: &[&str] = &["coin", "jump", "laser", "explosion", "hit", "powerup", "blip", "click"];

const RATE: u32 = 44_100;

#[derive(Clone, Copy)]
enum Wave {
    Square,
    Saw,
    Sine,
    Noise,
}

struct Rng(u64);
impl Rng {
    fn new(seed: u32) -> Self {
        Rng(seed as u64 ^ 0x9e37_79b9_7f4a_7c15 | 1)
    }
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 24) as f32
    }
    fn range(&mut self, a: f32, b: f32) -> f32 {
        a + (b - a) * self.next()
    }
}

struct Recipe {
    wave: Wave,
    freq: f32,
    /// Pitch change per second, as an exponent (negative slides down).
    slide: f32,
    duty: f32,
    attack: f32,
    sustain: f32,
    decay: f32,
    punch: f32,
    vib_depth: f32,
    vib_speed: f32,
    /// After arp_at seconds the pitch jumps by arp_mult (0: never).
    arp_at: f32,
    arp_mult: f32,
    /// One-pole low-pass, 0..1 (1 = open).
    lowpass: f32,
}

fn recipe(kind: &str, r: &mut Rng) -> Option<Recipe> {
    let base = Recipe { wave: Wave::Square, freq: 440.0, slide: 0.0, duty: 0.5, attack: 0.0, sustain: 0.05, decay: 0.2, punch: 0.0, vib_depth: 0.0, vib_speed: 0.0, arp_at: 0.0, arp_mult: 1.0, lowpass: 1.0 };
    Some(match kind {
        "coin" => Recipe { freq: r.range(800.0, 1300.0), sustain: r.range(0.04, 0.09), decay: r.range(0.15, 0.3), punch: r.range(0.3, 0.6), arp_at: r.range(0.04, 0.09), arp_mult: r.range(1.3, 1.6), duty: r.range(0.3, 0.5), ..base },
        "jump" => Recipe { freq: r.range(250.0, 450.0), slide: r.range(1.5, 3.0), duty: r.range(0.25, 0.5), sustain: r.range(0.05, 0.1), decay: r.range(0.15, 0.25), lowpass: r.range(0.5, 1.0), ..base },
        "laser" => Recipe { wave: if r.next() < 0.5 { Wave::Saw } else { Wave::Square }, freq: r.range(900.0, 1500.0), slide: -r.range(4.0, 8.0), duty: r.range(0.2, 0.5), sustain: r.range(0.05, 0.12), decay: r.range(0.1, 0.25), ..base },
        "explosion" => Recipe { wave: Wave::Noise, freq: r.range(60.0, 180.0), slide: -r.range(0.3, 1.2), sustain: r.range(0.1, 0.3), decay: r.range(0.4, 0.9), punch: r.range(0.3, 0.6), lowpass: r.range(0.2, 0.6), ..base },
        "hit" => Recipe { wave: if r.next() < 0.6 { Wave::Noise } else { Wave::Square }, freq: r.range(200.0, 500.0), slide: -r.range(2.0, 5.0), sustain: r.range(0.02, 0.06), decay: r.range(0.08, 0.18), punch: r.range(0.2, 0.5), lowpass: r.range(0.4, 0.9), ..base },
        "powerup" => Recipe { freq: r.range(300.0, 500.0), slide: r.range(1.0, 2.5), vib_depth: r.range(0.05, 0.15), vib_speed: r.range(10.0, 20.0), sustain: r.range(0.1, 0.2), decay: r.range(0.3, 0.5), arp_at: r.range(0.1, 0.2), arp_mult: r.range(1.2, 1.5), ..base },
        "blip" => Recipe { wave: if r.next() < 0.5 { Wave::Square } else { Wave::Sine }, freq: r.range(600.0, 1100.0), sustain: r.range(0.03, 0.06), decay: r.range(0.04, 0.1), duty: 0.5, ..base },
        "click" => Recipe { wave: Wave::Sine, freq: r.range(1200.0, 2200.0), slide: -r.range(0.0, 3.0), sustain: r.range(0.005, 0.015), decay: r.range(0.015, 0.035), ..base },
        _ => return None,
    })
}

/// Make a sound effect: (WAV bytes, seconds long).
pub fn make(kind: &str, seed: u32) -> Result<(Vec<u8>, f32)> {
    let mut r = Rng::new(seed);
    for _ in 0..4 {
        r.next();
    }
    let Some(p) = recipe(kind, &mut r) else { bail!("There's no sound called {kind}. Sounds: {}.", KINDS.join(", ")) };
    let total = p.attack + p.sustain + p.decay;
    let n = (total * RATE as f32) as usize;
    let mut out = Vec::with_capacity(n);
    let (mut phase, mut held, mut lp) = (0.0f32, 0.0f32, 0.0f32);
    for i in 0..n {
        let t = i as f32 / RATE as f32;
        let mut f = p.freq * (p.slide * t).exp();
        if p.arp_at > 0.0 && t > p.arp_at {
            f *= p.arp_mult;
        }
        f *= 1.0 + p.vib_depth * (std::f32::consts::TAU * p.vib_speed * t).sin();
        let f = f.clamp(20.0, 20_000.0);
        let before = phase;
        phase = (phase + f / RATE as f32).fract();
        let s = match p.wave {
            Wave::Square => if phase < p.duty { 1.0 } else { -1.0 },
            Wave::Saw => 1.0 - 2.0 * phase,
            Wave::Sine => (std::f32::consts::TAU * phase).sin(),
            Wave::Noise => {
                // New random values 32 times a cycle, as sfxr does: rumble
                // that still follows the pitch.
                if (phase * 32.0) as u32 != (before * 32.0) as u32 {
                    held = r.range(-1.0, 1.0);
                }
                held
            }
        };
        let env = if t < p.attack {
            t / p.attack.max(1e-4)
        } else if t < p.attack + p.sustain {
            1.0 + p.punch * (1.0 - (t - p.attack) / p.sustain.max(1e-4))
        } else {
            (1.0 - (t - p.attack - p.sustain) / p.decay.max(1e-4)).max(0.0)
        };
        lp += (s * env - lp) * p.lowpass.clamp(0.02, 1.0);
        out.push((lp * 0.45).clamp(-1.0, 1.0));
    }
    Ok((wav(&out), total))
}

/// 16-bit mono PCM WAV.
pub fn wav(samples: &[f32]) -> Vec<u8> {
    let data = samples.len() as u32 * 2;
    let mut b = Vec::with_capacity(44 + data as usize);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes()); // PCM
    b.extend_from_slice(&1u16.to_le_bytes()); // mono
    b.extend_from_slice(&RATE.to_le_bytes());
    b.extend_from_slice(&(RATE * 2).to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data.to_le_bytes());
    for s in samples {
        b.extend_from_slice(&((s * i16::MAX as f32) as i16).to_le_bytes());
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_sound_is_a_real_wav() {
        for k in KINDS {
            let (w, secs) = make(k, 7).unwrap();
            assert_eq!(&w[0..4], b"RIFF", "{k}");
            assert_eq!(&w[8..12], b"WAVE");
            assert!(secs > 0.0 && secs < 2.0, "{k}: {secs}");
            let loud = w[44..].chunks(2).map(|c| i16::from_le_bytes([c[0], c[1]]).unsigned_abs()).max().unwrap();
            assert!(loud > 2000, "{k} is audible: {loud}");
        }
    }

    #[test]
    fn a_seed_always_makes_the_same_sound_and_others_vary() {
        assert_eq!(make("coin", 1).unwrap().0, make("coin", 1).unwrap().0);
        assert_ne!(make("coin", 1).unwrap().0, make("coin", 2).unwrap().0);
        assert!(make("moo", 1).unwrap_err().to_string().contains("coin"));
    }
}
