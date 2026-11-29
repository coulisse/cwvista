use std::f64::consts::PI;

#[derive(Debug, PartialEq)]
pub struct Decoded {
    pub character: char,
    pub wpm: u32,
}

pub struct Detector {
    coeff: f64,
    sample_rate: u32,
    window: Vec<f64>,
    window_sum: f64,
    average: f64,
    floor: f64,
    noise_filter: bool,
}

impl Detector {
    pub fn new(sample_rate: u32, frequency: f64, floor: f64, block_size: usize) -> Self {
        let window: Vec<_> = (0..block_size)
            .map(|i| 0.5 - 0.5 * (2.0 * PI * i as f64 / (block_size - 1) as f64).cos())
            .collect();
        Self {
            coeff: 2.0 * (2.0 * PI * frequency / sample_rate as f64).cos(),
            sample_rate,
            window_sum: window.iter().sum(),
            window,
            average: floor / 0.6,
            floor,
            noise_filter: false,
        }
    }

    pub fn set_frequency(&mut self, frequency: f64) {
        self.coeff = 2.0 * (2.0 * PI * frequency / self.sample_rate as f64).cos();
        self.average = self.floor / 0.6;
    }

    pub fn set_noise_filter(&mut self, enabled: bool) {
        self.noise_filter = enabled;
    }

    pub fn process(&mut self, samples: &[i16]) -> (f64, bool) {
        let mut q1 = 0.0;
        let mut q2 = 0.0;
        let mut weighted_sum = 0.0;
        let mut weighted_power = 0.0;
        for (sample, window) in samples.iter().zip(&self.window) {
            let value = f64::from(*sample) / 32768.0;
            let q0 = self.coeff * q1 - q2 + value * window;
            q2 = q1;
            q1 = q0;
            if self.noise_filter {
                weighted_sum += value * window;
                weighted_power += value * value * window;
            }
        }
        let magnitude =
            2.0 * (q1 * q1 + q2 * q2 - self.coeff * q1 * q2).max(0.0).sqrt() / self.window_sum;
        if magnitude > self.floor {
            self.average += (magnitude - self.average) / 6.0;
        }
        let rms = if self.noise_filter {
            let mean = weighted_sum / self.window_sum;
            (weighted_power / self.window_sum - mean * mean)
                .max(0.0)
                .sqrt()
        } else {
            0.0
        };
        (
            magnitude,
            magnitude > (self.average * 0.6).max(self.floor)
                && (!self.noise_filter || magnitude > 0.7 * rms),
        )
    }
}

pub struct Decoder {
    dot: f64,
    raw: bool,
    raw_since: f64,
    state: bool,
    state_since: f64,
    code: String,
    emitted_letter: bool,
    emitted_word: bool,
}

impl Decoder {
    pub fn new(wpm: f64) -> Self {
        Self {
            dot: 1.2 / wpm,
            raw: false,
            raw_since: 0.0,
            state: false,
            state_since: 0.0,
            code: String::new(),
            emitted_letter: false,
            emitted_word: true,
        }
    }

    pub fn update(&mut self, raw: bool, time: f64) -> Vec<Decoded> {
        let mut output = Vec::new();
        if raw != self.raw {
            self.raw = raw;
            self.raw_since = time;
        }
        if self.raw != self.state && time - self.raw_since >= 0.006 {
            // Timestamp the beginning of the stable transition, not its confirmation.
            let transition = self.raw_since;
            if self.raw {
                self.emit_gaps(transition, &mut output);
                if transition - self.state_since >= self.dot * 5.0
                    && !self.emitted_word
                    && self.emitted_letter
                {
                    output.push(Decoded {
                        character: ' ',
                        wpm: self.wpm(),
                    });
                }
                self.emitted_letter = false;
                self.emitted_word = false;
            } else {
                let duration = transition - self.state_since;
                let is_dash = duration >= self.dot * 2.0;
                let measured_dot = if is_dash { duration / 3.0 } else { duration };
                if measured_dot > 0.0 {
                    self.dot = (self.dot * 2.0 + measured_dot) / 3.0;
                    self.code.push(if is_dash { '-' } else { '.' });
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
            self.code
                .push(if duration >= self.dot * 2.0 { '-' } else { '.' });
        }
        self.emit_letter(&mut output);
        output
    }

    fn emit_gaps(&mut self, time: f64, output: &mut Vec<Decoded>) {
        let gap = time - self.state_since;
        if gap >= self.dot * 2.0 && !self.emitted_letter {
            self.emit_letter(output);
            self.emitted_letter = true;
        }
    }

    fn emit_letter(&mut self, output: &mut Vec<Decoded>) {
        if !self.code.is_empty() {
            output.push(Decoded {
                character: translate(&self.code).unwrap_or('?'),
                wpm: self.wpm(),
            });
            self.code.clear();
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
        let mut detector = Detector::new(8000, 600.0, 0.01, 64);
        let tone: [i16; 64] = std::array::from_fn(|i| {
            (10000.0 * (2.0 * PI * 600.0 * i as f64 / 8000.0).sin()) as i16
        });
        assert!(detector.process(&tone).1);
        assert!(!detector.process(&[0; 64]).1);
    }

    #[test]
    fn detector_switches_frequency_during_streaming() {
        let mut detector = Detector::new(8000, 600.0, 0.01, 64);
        let tone: [i16; 64] = std::array::from_fn(|i| {
            (10000.0 * (2.0 * PI * 1200.0 * i as f64 / 8000.0).sin()) as i16
        });
        assert!(!detector.process(&tone).1);
        detector.set_frequency(1200.0);
        assert!(detector.process(&tone).1);
    }

    #[test]
    fn noise_filter_rejects_broadband_hiss_but_keeps_cw_tone() {
        let mut unfiltered = Detector::new(8000, 600.0, 0.01, 64);
        let mut filtered = Detector::new(8000, 600.0, 0.01, 64);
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
        assert!(raw_hits > 100);
        assert!(
            filtered_hits * 10 < raw_hits,
            "{filtered_hits} vs {raw_hits}"
        );
        assert!(signal_hits > 95, "only {signal_hits} tone blocks detected");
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
    fn lookup_supports_standard_and_original_question_mark() {
        assert_eq!(translate("..--.."), Some('?'));
        assert_eq!(translate("..-.."), Some('?'));
        assert_eq!(translate("........"), None);
    }
}
