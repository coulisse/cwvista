use std::collections::VecDeque;
use std::f64::consts::PI;

#[derive(Debug, PartialEq)]
pub struct Decoded {
    pub character: char,
    pub wpm: u32,
}

/// Minimum ratio between tone and average off-tone noise for the NR filter.
const NR_SNR: f64 = 3.0;

/// Where the received tone is relative to the target frequency.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToneOffset {
    Centered,
    /// The tone is above the target: raise the frequency.
    Higher,
    /// The tone is below the target: lower the frequency.
    Lower,
}

/// The tone counts as centered when it is within this many Hz of the target.
const CENTER_TOLERANCE_HZ: f64 = 25.0;
/// Analysis window for the centering check: longer than the detection window,
/// so that it can tell frequencies a few tens of Hz apart.
const CENTER_WINDOW_MS: usize = 100;

pub struct Detector {
    coeff: f64,
    noise_coeffs: [f64; 5],
    sample_rate: u32,
    window: Vec<f64>,
    window_sum: f64,
    noise_window: Vec<f64>,
    noise_window_sum: f64,
    center_window: Vec<f64>,
    center_window_sum: f64,
    center_coeffs: [f64; 3],
    offset: Option<ToneOffset>,
    history: VecDeque<f64>,
    average: f64,
    floor: f64,
    noise_filter: bool,
    off_level: f64,
    tone: bool,
}

impl Detector {
    pub fn new(sample_rate: u32, frequency: f64, floor: f64) -> Self {
        let window_size = (sample_rate as usize * 14) / 1000;
        let window: Vec<_> = (0..window_size)
            .map(|i| 0.5 - 0.5 * (2.0 * PI * i as f64 / (window_size - 1) as f64).cos())
            .collect();
        let noise_window_size = (sample_rate as usize * 28) / 1000;
        let noise_window: Vec<_> = (0..noise_window_size)
            .map(|i| 0.5 - 0.5 * (2.0 * PI * i as f64 / (noise_window_size - 1) as f64).cos())
            .collect();
        let center_size = (sample_rate as usize * CENTER_WINDOW_MS) / 1000;
        let center_window: Vec<_> = (0..center_size)
            .map(|i| 0.5 - 0.5 * (2.0 * PI * i as f64 / (center_size - 1) as f64).cos())
            .collect();
        Self {
            coeff: 2.0 * (2.0 * PI * frequency / sample_rate as f64).cos(),
            noise_coeffs: Self::noise_coeffs(sample_rate, frequency),
            sample_rate,
            window_sum: window.iter().sum(),
            window,
            noise_window_sum: noise_window.iter().sum(),
            noise_window,
            center_window_sum: center_window.iter().sum(),
            center_window,
            center_coeffs: Self::center_coeffs(sample_rate, frequency),
            offset: None,
            history: VecDeque::from(vec![
                0.0;
                window_size.max(noise_window_size).max(center_size)
            ]),
            average: floor / 0.6,
            floor,
            noise_filter: false,
            off_level: floor / NR_SNR,
            tone: false,
        }
    }

    pub fn set_frequency(&mut self, frequency: f64) {
        self.coeff = 2.0 * (2.0 * PI * frequency / self.sample_rate as f64).cos();
        self.noise_coeffs = Self::noise_coeffs(self.sample_rate, frequency);
        self.center_coeffs = Self::center_coeffs(self.sample_rate, frequency);
        self.offset = None;
        self.average = self.floor / 0.6;
        self.off_level = self.floor / NR_SNR;
        self.tone = false;
    }

    pub fn set_noise_filter(&mut self, enabled: bool) {
        self.noise_filter = enabled;
    }

    pub fn process(&mut self, samples: &[i16]) -> (f64, bool) {
        for sample in samples {
            self.history.pop_front();
            self.history.push_back(f64::from(*sample) / 32768.0);
        }
        let (magnitude, rms) = self.measure(&self.window, self.window_sum, self.coeff);
        let target = magnitude.max(self.floor / 0.6);
        self.average += (target - self.average) / if target < self.average { 30.0 } else { 6.0 };
        let noise = (rms * rms - magnitude * magnitude / 2.0).max(0.0).sqrt();
        let threshold = if self.tone {
            self.floor.max(self.average * 0.45).max(noise * 0.45)
        } else {
            self.floor.max(self.average * 0.6).max(noise * 0.55)
        };
        let noise_filter_passes = if self.noise_filter {
            let mut level: f64 = 0.0;
            let mut rms = 0.0;
            for coeff in self.noise_coeffs {
                let (measured, measured_rms) =
                    self.measure(&self.noise_window, self.noise_window_sum, coeff);
                level = level.max(measured);
                rms = measured_rms;
            }
            // Squelch: the tone must stand well above the noise level that was
            // measured at this frequency while no tone was present.
            level > 1.12 * rms && magnitude > NR_SNR * self.off_level
        } else {
            true
        };
        if !self.tone {
            let rate = if magnitude > self.off_level {
                200.0
            } else {
                50.0
            };
            self.off_level += (magnitude - self.off_level) / rate;
            self.off_level = self.off_level.max(self.floor / NR_SNR);
        }
        self.tone = magnitude > threshold && noise_filter_passes;
        self.offset = self.tone.then(|| self.tone_offset());
        (magnitude, self.tone)
    }

    /// Position of the tone relative to the target, `None` without a tone.
    pub fn offset(&self) -> Option<ToneOffset> {
        self.offset
    }

    /// The tone is centered when the target frequency carries more energy
    /// than two frequencies at twice the tolerance on either side: a tone
    /// exactly one tolerance away is equally strong at the target and at
    /// that side.
    fn tone_offset(&self) -> ToneOffset {
        let level = |coeff: f64| {
            self.measure(&self.center_window, self.center_window_sum, coeff)
                .0
        };
        let [below, target, above] = self.center_coeffs;
        let (target, below, above) = (level(target), level(below), level(above));
        if target >= below && target >= above {
            ToneOffset::Centered
        } else if above > below {
            ToneOffset::Higher
        } else {
            ToneOffset::Lower
        }
    }

    fn center_coeffs(sample_rate: u32, frequency: f64) -> [f64; 3] {
        std::array::from_fn(|i| {
            let frequency = frequency + (i as f64 - 1.0) * 2.0 * CENTER_TOLERANCE_HZ;
            2.0 * (2.0 * PI * frequency / sample_rate as f64).cos()
        })
    }

    fn noise_coeffs(sample_rate: u32, frequency: f64) -> [f64; 5] {
        std::array::from_fn(|i| {
            let frequency = frequency + (i as f64 - 2.0) * 40.0;
            2.0 * (2.0 * PI * frequency / sample_rate as f64).cos()
        })
    }

    fn measure(&self, window: &[f64], window_sum: f64, coeff: f64) -> (f64, f64) {
        let mut q1 = 0.0;
        let mut q2 = 0.0;
        let mut weighted_sum = 0.0;
        let mut weighted_power = 0.0;
        for (value, window) in self
            .history
            .iter()
            .skip(self.history.len() - window.len())
            .zip(window)
        {
            let q0 = coeff * q1 - q2 + value * window;
            q2 = q1;
            q1 = q0;
            weighted_sum += value * window;
            weighted_power += value * value * window;
        }
        let magnitude = 2.0 * (q1 * q1 + q2 * q2 - coeff * q1 * q2).max(0.0).sqrt() / window_sum;
        let mean = weighted_sum / window_sum;
        let rms = (weighted_power / window_sum - mean * mean).max(0.0).sqrt();
        (magnitude, rms)
    }
}

pub struct Decoder {
    dot: f64,
    raw: bool,
    raw_since: f64,
    state: bool,
    state_since: f64,
    gap_since: f64,
    pulses: Vec<f64>,
    dot_samples: VecDeque<f64>,
    emitted_letter: bool,
    emitted_word: bool,
    pending_word: bool,
}

impl Decoder {
    pub fn new(wpm: f64) -> Self {
        Self {
            dot: 1.2 / wpm,
            raw: false,
            raw_since: 0.0,
            state: false,
            state_since: 0.0,
            gap_since: 0.0,
            pulses: Vec::new(),
            dot_samples: VecDeque::new(),
            emitted_letter: false,
            emitted_word: true,
            pending_word: false,
        }
    }

    pub fn update(&mut self, raw: bool, time: f64) -> Vec<Decoded> {
        let mut output = Vec::new();
        if raw != self.raw {
            self.raw = raw;
            self.raw_since = time;
        }
        let debounce = (self.dot * 0.12).clamp(0.004, 0.008);
        if self.raw != self.state && time - self.raw_since >= debounce {
            // Timestamp the beginning of the stable transition, not its confirmation.
            let transition = self.raw_since;
            if self.raw {
                let gap = transition - self.gap_since;
                if let Some(&previous) = self.pulses.last() {
                    let short_gap = gap >= 0.012
                        && gap < self.dot * 0.7
                        && (2.2..=4.2).contains(&(previous / gap));
                    let short_pulse = previous >= 0.012
                        && previous < self.dot * 0.7
                        && (2.2..=4.2).contains(&(gap / previous));
                    if short_gap || short_pulse {
                        self.dot = if short_gap { gap } else { previous }.clamp(0.012, 0.24);
                        self.dot_samples.clear();
                    }
                }
                self.emit_gaps(transition, &mut output);
                self.pending_word |=
                    gap >= self.dot * 5.0 && !self.emitted_word && self.emitted_letter;
            } else {
                let duration = transition - self.state_since;
                if duration >= (self.dot * 0.4).min(0.012) {
                    let reacquire = self.pending_word || self.emitted_word;
                    if self.pending_word {
                        output.push(Decoded {
                            character: ' ',
                            wpm: self.wpm(),
                        });
                    }
                    self.pending_word = false;
                    self.emitted_letter = false;
                    self.emitted_word = false;
                    self.gap_since = transition;
                    let ratio = duration / self.dot;
                    let measured_dot = if (0.65..=1.35).contains(&ratio) {
                        Some(duration)
                    } else if ratio >= 2.1 && duration <= 0.80 {
                        Some(duration / 3.0)
                    } else {
                        None
                    };
                    if let Some(measured_dot) = measured_dot {
                        if reacquire && ratio > 4.2 {
                            self.dot = ((self.dot + measured_dot) * 0.5).clamp(0.012, 0.24);
                            self.dot_samples.clear();
                        }
                        self.dot_samples.push_back(measured_dot);
                        if self.dot_samples.len() > 7 {
                            self.dot_samples.pop_front();
                        }
                        let mut sorted: Vec<_> = self.dot_samples.iter().copied().collect();
                        sorted.sort_by(f64::total_cmp);
                        let median = sorted[sorted.len() / 2];
                        if !(reacquire && ratio > 4.2) {
                            self.dot = (self.dot * 0.7 + median * 0.3).clamp(0.012, 0.24);
                        }
                    }
                    self.pulses.push(duration);
                }
            }
            self.state = self.raw;
            self.state_since = transition;
        }
        if !self.state {
            // Avoid committing a gap while a possible new tone is being debounced.
            let gap_end = if self.raw { self.raw_since } else { time };
            self.emit_gaps(gap_end, &mut output);
        }
        output
    }

    pub fn finish(&mut self, time: f64) -> Vec<Decoded> {
        let mut output = Vec::new();
        if self.state {
            let duration = time - self.state_since;
            if duration >= (self.dot * 0.4).min(0.012) {
                if self.pending_word {
                    output.push(Decoded {
                        character: ' ',
                        wpm: self.wpm(),
                    });
                }
                self.pulses.push(duration);
            }
        }
        self.emit_letter(&mut output);
        output
    }

    fn emit_gaps(&mut self, time: f64, output: &mut Vec<Decoded>) {
        let gap = time - self.gap_since;
        if gap >= self.dot * 2.0 && !self.emitted_letter {
            self.emit_letter(output);
            self.emitted_letter = true;
        }
    }

    fn emit_letter(&mut self, output: &mut Vec<Decoded>) {
        if !self.pulses.is_empty() {
            let code: String = self
                .pulses
                .iter()
                .map(|duration| {
                    if *duration >= self.dot * 2.0 {
                        '-'
                    } else {
                        '.'
                    }
                })
                .collect();
            output.push(Decoded {
                character: translate(&code).unwrap_or('?'),
                wpm: self.wpm(),
            });
            self.pulses.clear();
        }
    }

    fn wpm(&self) -> u32 {
        (1.2 / self.dot).round().clamp(1.0, 999.0) as u32
    }
}

fn translate(code: &str) -> Option<char> {
    const TABLE: &[(&str, char)] = &[
        (".-", 'A'),
        ("-...", 'B'),
        ("-.-.", 'C'),
        ("-..", 'D'),
        (".", 'E'),
        ("..-.", 'F'),
        ("--.", 'G'),
        ("....", 'H'),
        ("..", 'I'),
        (".---", 'J'),
        ("-.-", 'K'),
        (".-..", 'L'),
        ("--", 'M'),
        ("-.", 'N'),
        ("---", 'O'),
        (".--.", 'P'),
        ("--.-", 'Q'),
        (".-.", 'R'),
        ("...", 'S'),
        ("-", 'T'),
        ("..-", 'U'),
        ("...-", 'V'),
        (".--", 'W'),
        ("-..-", 'X'),
        ("-.--", 'Y'),
        ("--..", 'Z'),
        ("-----", '0'),
        (".----", '1'),
        ("..---", '2'),
        ("...--", '3'),
        ("....-", '4'),
        (".....", '5'),
        ("-....", '6'),
        ("--...", '7'),
        ("---..", '8'),
        ("----.", '9'),
        ("---...", ':'),
        (".-.-.-", '.'),
        ("--..--", ','),
        ("..--..", '?'),
        ("..-..", '?'),
        (".--.-.", '@'),
        ("-.-.--", '!'),
        (".----.", '\''),
        ("-..-.", '/'),
        ("-.--.", '('),
        ("-.--.-", ')'),
        (".-...", '_'),
        ("...-..-", '$'),
        ("...-.-", '>'),
        (".-.-", '<'),
        ("...-.", '~'),
        (".-.-.", '+'),
        ("-...-", '='),
        ("-....-", '-'),
    ];
    TABLE
        .iter()
        .find_map(|(pattern, value)| (*pattern == code).then_some(*value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detector_selects_target_and_rejects_silence() {
        let mut detector = Detector::new(8000, 600.0, 0.01);
        let tone: [i16; 64] = std::array::from_fn(|i| {
            (10000.0 * (2.0 * PI * 600.0 * i as f64 / 8000.0).sin()) as i16
        });
        detector.process(&tone);
        assert!(detector.process(&tone).1);
        detector.process(&[0; 64]);
        assert!(!detector.process(&[0; 64]).1);
    }

    /// Feed a continuous tone in 4 ms blocks, like the real capture loop.
    fn feed_tone(detector: &mut Detector, frequency: f64, seconds: f64) -> Option<ToneOffset> {
        let total = (8000.0 * seconds) as usize;
        let mut result = None;
        for start in (0..total).step_by(32) {
            let block: Vec<i16> = (start..start + 32)
                .map(|i| (10000.0 * (2.0 * PI * frequency * i as f64 / 8000.0).sin()) as i16)
                .collect();
            detector.process(&block);
            result = detector.offset();
        }
        result
    }

    #[test]
    fn offset_tells_where_the_tone_is() {
        use ToneOffset::*;
        for (frequency, expected) in [
            (600.0, Centered),
            (612.0, Centered),
            (588.0, Centered),
            (640.0, Higher),
            (660.0, Higher),
            (560.0, Lower),
            (540.0, Lower),
        ] {
            let mut detector = Detector::new(8000, 600.0, 0.01);
            assert_eq!(
                feed_tone(&mut detector, frequency, 0.4),
                Some(expected),
                "{frequency} Hz"
            );
        }
    }

    #[test]
    fn offset_follows_frequency_changes_and_silence() {
        let mut detector = Detector::new(8000, 684.0, 0.01);
        assert_eq!(
            feed_tone(&mut detector, 684.0, 0.4),
            Some(ToneOffset::Centered)
        );
        detector.set_frequency(600.0);
        assert_eq!(detector.offset(), None);
        assert_eq!(
            feed_tone(&mut detector, 684.0, 0.4),
            Some(ToneOffset::Higher)
        );
        detector.process(&[0; 800]);
        assert_eq!(detector.offset(), None);
    }

    #[test]
    fn noise_filter_squelches_noise_but_keeps_tone() {
        let mut seed = 12345u32;
        let mut noise = move || -> i16 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (((seed >> 16) as f64 / 65536.0 - 0.5) * 6000.0) as i16
        };
        let count = |enabled: bool, noise: &mut dyn FnMut() -> i16| {
            let mut detector = Detector::new(8000, 600.0, 0.001);
            detector.set_noise_filter(enabled);
            let mut on = 0;
            let mut tone_on = 0;
            for block in 0..2000 {
                let samples: Vec<i16> = (0..32).map(|_| noise()).collect();
                on += usize::from(detector.process(&samples).1);
                let _ = block;
            }
            for block in 0..100 {
                let samples: Vec<i16> = (0..32)
                    .map(|i| {
                        let t = (block * 32 + i) as f64 / 8000.0;
                        (4000.0 * (2.0 * PI * 600.0 * t).sin()) as i16 + noise()
                    })
                    .collect();
                tone_on += usize::from(detector.process(&samples).1);
            }
            (on, tone_on)
        };
        let (off_false, _) = count(false, &mut noise);
        let (nr_false, nr_tone) = count(true, &mut noise);
        eprintln!("false off={off_false} nr={nr_false} tone={nr_tone}");
        assert!(nr_false * 4 <= off_false.max(4));
        assert!(nr_tone > 60);
    }

    #[test]
    fn detector_switches_frequency_during_streaming() {
        let tone = |block: usize| -> [i16; 64] {
            std::array::from_fn(|i| {
                (10000.0 * (2.0 * PI * 1200.0 * (block * 64 + i) as f64 / 8000.0).sin()) as i16
            })
        };
        for enabled in [false, true] {
            let mut detector = Detector::new(8000, 600.0, 0.01);
            detector.set_noise_filter(enabled);
            assert!(!detector.process(&tone(0)).1);
            assert!(!detector.process(&tone(1)).1);
            detector.set_frequency(1200.0);
            assert!(detector.process(&tone(2)).1);
        }
    }

    #[test]
    fn noise_filter_rejects_broadband_hiss_but_keeps_cw_tone() {
        let mut unfiltered = Detector::new(8000, 600.0, 0.01);
        let mut filtered = Detector::new(8000, 600.0, 0.01);
        filtered.set_noise_filter(true);
        let mut seed = 0x1234_5678u32;
        let mut raw_hits = 0;
        let mut filtered_hits = 0;
        let mut signal_hits = 0;
        for block in 0..600 {
            let noise: [i16; 64] = std::array::from_fn(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                ((seed >> 16) as i32 * 16_000 / 65_535 - 8_000) as i16
            });
            if block < 500 {
                let (raw_level, raw_tone) = unfiltered.process(&noise);
                let (filtered_level, filtered_tone) = filtered.process(&noise);
                assert_eq!(raw_level, filtered_level);
                raw_hits += usize::from(raw_tone);
                filtered_hits += usize::from(filtered_tone);
            } else {
                let tone_and_noise: [i16; 64] = std::array::from_fn(|i| {
                    let position = block * 64 + i;
                    let tone = 10_000.0 * (2.0 * PI * 600.0 * position as f64 / 8000.0).sin();
                    (tone as i16) + noise[i]
                });
                signal_hits += usize::from(filtered.process(&tone_and_noise).1);
            }
        }
        assert!(raw_hits < 20, "too many noise detections: {raw_hits}");
        assert!(filtered_hits <= raw_hits, "{filtered_hits} vs {raw_hits}");
        assert!(signal_hits > 95, "only {signal_hits} tone blocks detected");
    }

    #[test]
    fn noise_filter_reduces_decoding_of_band_limited_noise() {
        let taps: Vec<f64> = (0..129)
            .map(|i| {
                let offset = i as f64 - 64.0;
                let band = if offset == 0.0 {
                    2.0 * (800.0 - 400.0) / 8000.0
                } else {
                    ((2.0 * PI * 800.0 * offset / 8000.0).sin()
                        - (2.0 * PI * 400.0 * offset / 8000.0).sin())
                        / (PI * offset)
                };
                band * (0.5 - 0.5 * (2.0 * PI * i as f64 / 128.0).cos())
            })
            .collect();
        let mut seed = 0x1234_5678u32;
        let mut input = VecDeque::from(vec![0.0; taps.len()]);
        let mut noise = Vec::new();
        for _ in 0..8000 * 15 {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            input.pop_front();
            input.push_back(f64::from((seed >> 16) as i32 - 32768) / 1.5);
            let sample: f64 = input.iter().zip(&taps).map(|(x, tap)| x * tap).sum();
            noise.push(sample as i16);
        }

        let decoded_count = |enabled| {
            let mut detector = Detector::new(8000, 600.0, 0.01);
            detector.set_noise_filter(enabled);
            let mut decoder = Decoder::new(20.0);
            noise
                .as_chunks::<32>()
                .0
                .iter()
                .enumerate()
                .map(|(i, block)| {
                    let (_, tone) = detector.process(block);
                    decoder.update(tone, ((i + 1) * 32) as f64 / 8000.0).len()
                })
                .sum::<usize>()
        };
        let unfiltered = decoded_count(false);
        let filtered = decoded_count(true);
        assert!(
            unfiltered > 10,
            "noise did not trigger the decoder: {unfiltered}"
        );
        assert!(
            filtered * 2 < unfiltered,
            "NR decoded {filtered} characters versus {unfiltered} without NR"
        );
    }

    #[test]
    fn noise_blanker_and_gaps_decode_words() {
        let mut decoder = Decoder::new(20.0);
        let mut result = String::new();
        let mut sample = |state, t| {
            for item in decoder.update(state, t) {
                result.push(item.character);
            }
        };
        sample(true, 0.1);
        sample(false, 0.103); // rejected glitch
        sample(true, 0.2);
        sample(true, 0.208);
        sample(false, 0.26);
        sample(false, 0.268);
        sample(false, 0.40);
        sample(false, 0.60);
        sample(true, 0.7);
        sample(true, 0.708);
        sample(false, 0.88);
        sample(false, 0.888);
        sample(false, 1.1);
        assert_eq!(result, "E T");
    }

    #[test]
    fn rejected_impulse_does_not_create_a_word_or_change_speed() {
        let mut decoder = Decoder::new(20.0);
        let mut output = String::new();
        for (tone, time) in [
            (true, 0.1),
            (true, 0.108),
            (false, 0.108),
            (false, 0.116),
            (false, 0.8),
            (true, 0.9),
            (true, 0.908),
            (false, 0.96),
            (false, 0.968),
            (false, 1.2),
        ] {
            output.extend(
                decoder
                    .update(tone, time)
                    .into_iter()
                    .map(|item| item.character),
            );
        }
        assert_eq!(output, "E");
        assert!((18..=22).contains(&decoder.wpm()));
    }

    #[test]
    fn rejected_impulse_does_not_split_a_word_gap() {
        let mut decoder = Decoder::new(20.0);
        let mut output = String::new();
        for (tone, time) in [
            (true, 0.1),
            (true, 0.108),
            (false, 0.16),
            (false, 0.168),
            (false, 0.35),
            (true, 0.36),
            (true, 0.368),
            (false, 0.368),
            (false, 0.376),
            (true, 0.55),
            (true, 0.558),
            (false, 0.61),
            (false, 0.618),
            (false, 0.8),
        ] {
            output.extend(
                decoder
                    .update(tone, time)
                    .into_iter()
                    .map(|item| item.character),
            );
        }
        assert_eq!(output, "E E");
    }

    #[test]
    fn acquires_fast_single_dit_letters_from_slower_initial_speed() {
        let mut decoder = Decoder::new(20.0);
        let mut output = String::new();
        let dot = 0.03;
        for index in 0..4 {
            let start = 0.2 + index as f64 * dot * 4.0;
            for (tone, time) in [
                (true, start),
                (true, start + 0.008),
                (false, start + dot),
                (false, start + dot + 0.008),
            ] {
                output.extend(
                    decoder
                        .update(tone, time)
                        .into_iter()
                        .map(|item| item.character),
                );
            }
        }
        output.extend(
            decoder
                .update(false, 1.0)
                .into_iter()
                .map(|item| item.character),
        );
        assert_eq!(output, "EEEE");
    }

    #[test]
    fn lookup_supports_standard_and_original_question_mark() {
        assert_eq!(translate("..--.."), Some('?'));
        assert_eq!(translate("..-.."), Some('?'));
        assert_eq!(translate("........"), None);
    }
}
