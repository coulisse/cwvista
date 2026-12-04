use super::*;

impl Display {
    pub fn level(
        &mut self,
        level: f64,
        window_peak: f64,
        (tone, offset): (bool, Option<ToneOffset>),
        samples: &[(Instant, f64)],
    ) -> io::Result<()> {
        self.update_level(level, window_peak, Instant::now());
        self.receiving_tone = tone && !self.transmitting;
        self.tone_offset = offset.filter(|_| self.receiving_tone);
        self.update_signal_history(samples);
        if !self.word_complete
            && self
                .last_character
                .is_some_and(|last| last.elapsed() >= Duration::from_secs(2))
        {
            self.word_complete = true;
            self.update_callsigns();
        }
        self.draw()
    }

    pub(super) fn update_signal_history(&mut self, samples: &[(Instant, f64)]) {
        for &sample in samples {
            if self
                .signal_history_since
                .is_some_and(|since| sample.0 <= since)
            {
                continue;
            }
            self.signal_history.push_back(sample);
            if self.signal_history.len() > SIGNAL_SAMPLES {
                self.signal_history.pop_front();
            }
        }
    }

    pub(super) fn update_level(&mut self, level: f64, window_peak: f64, now: Instant) {
        let decayed = self.level_updated_at.map_or(0.0, |previous| {
            let elapsed = now.saturating_duration_since(previous).as_secs_f64();
            self.level * 10.0_f64.powf(-METER_FALL_DB_PER_SECOND * elapsed / 20.0)
        });
        self.level = level.max(if decayed <= METER_FLOOR { 0.0 } else { decayed });
        self.level_updated_at = Some(now);
        if self.peak_until.is_none_or(|until| now >= until) || window_peak >= self.peak {
            self.peak = window_peak;
            self.peak_until = (window_peak > 0.0).then_some(now + PEAK_HOLD);
        }
    }

    pub fn frequency(&mut self, frequency: f64) -> io::Result<()> {
        self.frequency = frequency;
        self.draw()
    }

    pub fn set_radio_frequency(&mut self, frequency: Option<u64>) {
        self.radio_frequency = Some(frequency);
    }

    pub fn set_radio_strength(&mut self, strength: RadioStrength) {
        self.radio_strength = strength;
    }

    pub fn redraw(&self) -> io::Result<()> {
        self.draw()
    }

    pub fn noise_filter(&mut self, enabled: bool) -> io::Result<()> {
        self.noise_filter = enabled;
        self.draw()
    }

    pub fn ollama_status(&mut self, status: Status) -> io::Result<()> {
        self.update_ollama_status(status);
        self.draw()
    }

    pub(super) fn update_ollama_status(&mut self, status: Status) {
        self.ollama = Some(status);
    }
}
