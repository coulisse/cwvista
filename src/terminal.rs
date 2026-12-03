use std::collections::VecDeque;
use std::io::{self, IsTerminal, Write};
use std::os::unix::fs::MetadataExt;
use std::time::{Duration, Instant};

use crate::callsign::{self, Database};
use crate::correction::{Phase, Status};
use crate::tuning::ScreenCommand;
use unicode_width::UnicodeWidthChar;

const HISTORY_LIMIT: usize = 100_000;
const PEAK_HOLD: Duration = Duration::from_secs(2);
const METER_WIDTH: usize = 16;
const RADIO_METER_WIDTH: usize = 10;
const METER_FALL_DB_PER_SECOND: f64 = 30.0;
const METER_FLOOR: f64 = 0.001;
const PEAK_STYLE: &str = "\x1b[1;95;48;5;237m";

/// Terminal styles (SGR sequences). Colors: cyan labels, green = good, pink = transmit.
mod style {
    /// Default text.
    pub const RESET: &str = "\x1b[0m";
    pub const BOLD: &str = "\x1b[1m";
    pub const DIM: &str = "\x1b[2m";
    pub const LABEL: &str = "\x1b[0;36m";
    /// Good state: callsigns, S-meter, NR on, AI working.
    pub const OK: &str = "\x1b[1;92m";
    /// TX title, prompt and indicator.
    pub const TRANSMIT: &str = "\x1b[1;95m";
    pub const ACCENT: &str = "\x1b[1;36m";
    /// Errors and the red AI dot.
    pub const ERROR: &str = "\x1b[1;91m";
    pub const ERROR_TEXT: &str = "\x1b[0;91m";
    pub const MUTED: &str = "\x1b[90m";
    pub const OWN_CALLSIGN: &str = "\x1b[1;96m";
    pub const HINT: &str = "\x1b[3;2m";
    pub const RULE: &str = "\x1b[2;36m";
    /// Text waiting for AI correction.
    pub const PENDING: &str = "\x1b[1;93m";
    /// Text corrected by the AI.
    pub const CHANGED: &str = "\x1b[0;96m";
    /// Text already sent.
    pub const TRANSMITTED: &str = "\x1b[0;95m";
    /// Character being sent right now.
    pub const SENDING: &str = "\x1b[1;38;5;198m";
    pub const BORDER: &str = "\x1b[0;35m";
    pub const METER_EMPTY: &str = "\x1b[48;5;237m";
    pub const METER_HIGH: &str = "\x1b[1;31;48;5;237m";
    pub const METER_MID: &str = "\x1b[1;33;48;5;237m";
    pub const METER_LOW: &str = "\x1b[1;32;48;5;237m";
}

const CALLSIGN_ROWS: usize = 3;
pub const SIGNAL_INTERVAL: Duration = Duration::from_millis(100);
const SIGNAL_SAMPLES: usize = 64;
const SIGNAL_GRAPH_ROWS: usize = 1;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RadioStrength {
    Unavailable,
    Unsupported,
    Measured(i32),
}

fn format_radio_strength(strength: RadioStrength) -> String {
    let value = match strength {
        RadioStrength::Unavailable => "S?".to_owned(),
        RadioStrength::Unsupported => "S--".to_owned(),
        RadioStrength::Measured(db) if db < -48 => "<S1".to_owned(),
        RadioStrength::Measured(db) if db < 0 => format!("S{}", 9 - (-db + 3) / 6),
        RadioStrength::Measured(0) => "S9".to_owned(),
        RadioStrength::Measured(db) if db > 999 => ">+999".to_owned(),
        RadioStrength::Measured(db) if db >= 100 => format!("+{db}"),
        RadioStrength::Measured(db) => format!("S9+{db}"),
    };
    format!("{value:<5}")
}

fn radio_meter(strength: RadioStrength) -> String {
    match strength {
        RadioStrength::Measured(db) => {
            let filled = ((db.clamp(-54, 60) + 54) as usize * RADIO_METER_WIDTH + 113) / 114;
            format!("{}{}", "█".repeat(filled), "░".repeat(RADIO_METER_WIDTH - filled))
        }
        RadioStrength::Unavailable | RadioStrength::Unsupported => "─".repeat(RADIO_METER_WIDTH),
    }
}

pub fn format_radio_frequency(hz: u64) -> String {
    let digits = hz.to_string();
    if digits.len() == 1 {
        return "0".into();
    }
    let mut formatted = String::new();
    for (index, digit) in digits.chars().enumerate().take(digits.len() - 1) {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            formatted.push('.');
        }
        formatted.push(digit);
    }
    formatted
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TextStyle {
    Normal,
    Pending,
    Changed,
    /// Transmitted text.
    Transmitted,
    /// The character being transmitted right now.
    Sending,
}

pub fn shared_terminal() -> bool {
    if std::env::var("TERM").is_ok_and(|term| term == "dumb")
        || !io::stdout().is_terminal()
        || !io::stderr().is_terminal()
    {
        return false;
    }
    match (
        std::fs::metadata("/proc/self/fd/1"),
        std::fs::metadata("/proc/self/fd/2"),
    ) {
        (Ok(stdout), Ok(stderr)) => stdout.rdev() == stderr.rdev(),
        _ => false,
    }
}

pub struct Display {
    text: VecDeque<(u64, char, TextStyle)>,
    next_source: u64,
    tx_remaining: usize,
    tx_active_back: Option<usize>,
    level: f64,
    level_updated_at: Option<Instant>,
    peak: f64,
    peak_until: Option<Instant>,
    signal_history: VecDeque<(Instant, f64)>,
    signal_history_since: Option<Instant>,
    wpm: u32,
    frequency: f64,
    radio_frequency: Option<Option<u64>>,
    radio_strength: RadioStrength,
    receiving_tone: bool,
    ollama: Option<Status>,
    noise_filter: bool,
    callsigns_enabled: bool,
    mycallsign: Option<String>,
    callsigns: Option<Database>,
    callsign_marks: Vec<bool>,
    callsign_info: Vec<String>,
    recent_callsigns: Vec<(String, String)>,
    callsigns_since: u64,
    callsign_corrections: Vec<(String, String)>,
    callsign_error: Option<String>,
    last_character: Option<Instant>,
    word_complete: bool,
    input: Option<String>,
    input_cursor: usize,
    input_error: Option<String>,
    help_visible: bool,
    transmitting: bool,
}

impl Display {
    pub fn new(ollama: bool, frequency: f64) -> Self {
        Self {
            text: VecDeque::new(),
            next_source: 0,
            tx_remaining: 0,
            tx_active_back: None,
            level: 0.0,
            level_updated_at: None,
            peak: 0.0,
            peak_until: None,
            signal_history: VecDeque::new(),
            signal_history_since: None,
            wpm: 0,
            frequency,
            radio_frequency: None,
            radio_strength: RadioStrength::Unavailable,
            receiving_tone: false,
            ollama: ollama.then(Status::new),
            noise_filter: false,
            callsigns_enabled: false,
            mycallsign: None,
            callsigns: None,
            callsign_marks: Vec::new(),
            callsign_info: Vec::new(),
            recent_callsigns: Vec::new(),
            callsigns_since: 0,
            callsign_corrections: Vec::new(),
            callsign_error: None,
            last_character: None,
            word_complete: false,
            input: None,
            input_cursor: 0,
            input_error: None,
            help_visible: false,
            transmitting: false,
        }
    }

    pub fn enable_input(&mut self) {
        self.input = Some(String::new());
    }

    pub fn input(&mut self, input: &str, cursor: usize, error: Option<String>) -> io::Result<()> {
        if !input.is_empty() {
            self.help_visible = false;
        }
        self.input = Some(input.to_owned());
        self.input_cursor = cursor;
        self.input_error = error;
        self.draw()
    }

    pub fn screen_command(&mut self, command: ScreenCommand) {
        self.help_visible = false;
        match command {
            ScreenCommand::Clear => {
                self.text.clear();
                self.callsign_marks.clear();
                self.callsign_corrections.clear();
                self.last_character = None;
                self.word_complete = false;
            }
            ScreenCommand::ClearCalls => {
                self.recent_callsigns.clear();
                self.callsign_corrections.clear();
                self.callsigns_since = self.next_source;
            }
            ScreenCommand::ClearAudio => {
                self.signal_history.clear();
                self.signal_history_since = Some(Instant::now());
            }
            ScreenCommand::Redraw => {}
            ScreenCommand::Help => self.help_visible = true,
        }
    }

    /// Show the whole message at once; `transmitted` then highlights each character.
    pub fn transmit_start(&mut self, message: &str) -> io::Result<()> {
        self.transmitting = true;
        self.receiving_tone = false;
        if self.text.back().is_some_and(|(_, c, _)| *c != '\n') {
            self.push_transmitted('\n');
        }
        for character in message.chars() {
            self.push_transmitted(character);
        }
        self.tx_remaining = message.chars().count();
        self.draw()
    }

    /// The next character of the message is now being sent.
    pub fn transmitted(&mut self, character: char) -> io::Result<()> {
        if self.tx_remaining == 0 {
            self.push_transmitted(character);
        } else {
            // Spaces do not move the highlight: the last letter stays bold
            // until the next letter starts.
            if character != ' ' {
                self.clear_sending();
                let index = self.text.len().saturating_sub(self.tx_remaining);
                if let Some(entry) = self.text.get_mut(index) {
                    entry.2 = TextStyle::Sending;
                }
                self.tx_active_back = Some(self.tx_remaining);
            }
            self.tx_remaining -= 1;
        }
        self.word_complete = false;
        self.last_character = Some(Instant::now());
        self.update_callsigns();
        self.draw()
    }

    fn clear_sending(&mut self) {
        // Distances from the end stay valid when earlier received text is corrected.
        if let Some(back) = self.tx_active_back.take() {
            if let Some(index) = self.text.len().checked_sub(back) {
                if let Some(entry) = self.text.get_mut(index) {
                    if entry.2 == TextStyle::Sending {
                        entry.2 = TextStyle::Transmitted;
                    }
                }
            }
        }
    }

    pub fn transmit_end(&mut self) -> io::Result<()> {
        self.transmitting = false;
        self.tx_remaining = 0;
        self.clear_sending();
        for entry in &mut self.text {
            if entry.2 == TextStyle::Sending {
                entry.2 = TextStyle::Transmitted;
            }
        }
        if self.text.back().is_some_and(|(_, c, _)| *c != '\n') {
            self.push_transmitted('\n');
        }
        self.update_callsigns();
        self.draw()
    }

    fn push_transmitted(&mut self, character: char) {
        if self.text.len() == HISTORY_LIMIT {
            self.text.pop_front();
        }
        self.text
            .push_back((u64::MAX, character, TextStyle::Transmitted));
    }

    pub fn receive_pause(&mut self) -> io::Result<()> {
        if self.text.back().is_some_and(|(_, c, _)| *c != '\n') {
            if self.text.len() == HISTORY_LIMIT {
                self.text.pop_front();
            }
            self.text.push_back((u64::MAX, '\n', TextStyle::Normal));
            self.update_callsigns();
            self.draw()?;
        }
        Ok(())
    }

    pub fn enable_callsigns(&mut self) {
        self.callsigns_enabled = true;
        self.refresh_cache_info();
    }

    fn refresh_cache_info(&mut self) {
        self.callsign_info = match callsign::cache_path() {
            Ok(path) => callsign::cache_information(&path).into(),
            Err(error) => vec![format!("CTY cache path unavailable: {error}")],
        };
    }

    pub fn set_mycallsign(&mut self, callsign: Option<String>) {
        self.mycallsign = callsign;
    }

    pub fn callsign_database(&mut self, result: Result<Database, String>) -> io::Result<()> {
        match result {
            Ok(database) => {
                self.callsigns = Some(database);
                self.callsign_error = None;
                self.refresh_cache_info();
                self.update_callsigns();
            }
            Err(error) => self.callsign_error = Some(error),
        }
        self.draw()
    }

    fn update_callsigns(&mut self) {
        if !self.callsigns_enabled {
            return;
        }
        self.callsign_marks = vec![false; self.text.len()];
        let Some(database) = &self.callsigns else {
            return;
        };
        let text: Vec<_> = self.text.iter().collect();
        let mut active = Vec::new();
        let mut start = 0;
        let is_token = |entry: &(u64, char, TextStyle)| {
            !matches!(entry.2, TextStyle::Transmitted | TextStyle::Sending)
                && (entry.1.is_ascii_alphanumeric() || entry.1 == '/')
        };
        while start < text.len() {
            if !is_token(text[start]) {
                start += 1;
                continue;
            }
            let mut end = start + 1;
            while end < text.len() && is_token(text[end]) {
                end += 1;
            }
            if end < text.len() || self.word_complete {
                let token: String = text[start..end].iter().map(|entry| entry.1).collect();
                if self.mycallsign.as_deref().is_some_and(|own| {
                    token.split('/').any(|part| part.eq_ignore_ascii_case(own))
                }) {
                    start = end;
                    continue;
                }
                let pending = text[start..end]
                    .iter()
                    .any(|entry| entry.2 == TextStyle::Pending);
                let already_shown = self.recent_callsigns.iter().any(|(name, _)| {
                    name.eq_ignore_ascii_case(&token)
                });
                if let Some(entity) = database.lookup(&token).filter(|_| !pending || already_shown) {
                    if !pending {
                        self.callsign_marks[start..end].fill(true);
                    }
                    if !text[start..end].iter().any(|entry| entry.0 >= self.callsigns_since) {
                        start = end;
                        continue;
                    }
                    let longitude = entity
                        .longitude
                        .parse::<f64>()
                        .map(|n| format!("{:+.2}", -n))
                        .unwrap_or_else(|_| "?".into());
                    let utc = entity
                        .utc
                        .parse::<f64>()
                        .map(|n| format!("{:+.1}", -n))
                        .unwrap_or_else(|_| "?".into());
                    let info = format!(
                        "{} · {} · {} · CQ {} · ITU {} · lat {} lon E {} · UTC{}",
                        token,
                        entity.country,
                        entity.continent,
                        entity.cq,
                        entity.itu,
                        entity.latitude,
                        longitude,
                        utc
                    );
                    active.retain(|(previous, _): &(String, String)| {
                        !previous.eq_ignore_ascii_case(&token)
                    });
                    active.push((token, info));
                    if active.len() > CALLSIGN_ROWS {
                        active.remove(0);
                    }
                }
            }
            start = end;
        }
        let mut slots = std::mem::take(&mut self.recent_callsigns);
        slots.retain(|(name, _)| {
            !active.iter().any(|(active_name, _)| name.eq_ignore_ascii_case(active_name))
                && !self.callsign_corrections.iter().any(|(old, _)| name.eq_ignore_ascii_case(old))
        });
        slots.extend(active);
        if slots.len() > CALLSIGN_ROWS {
            slots.drain(..slots.len() - CALLSIGN_ROWS);
        }
        self.callsign_corrections.clear();
        self.recent_callsigns = slots;
    }

    pub fn finish_callsign(&mut self) -> io::Result<()> {
        if self.callsigns_enabled {
            self.word_complete = true;
            self.update_callsigns();
            self.draw()?;
        }
        Ok(())
    }

    pub fn character(&mut self, character: char, wpm: u32) -> io::Result<()> {
        if self.text.len() == HISTORY_LIMIT {
            self.text.pop_front();
        }
        self.text
            .push_back((self.next_source, character, TextStyle::Normal));
        self.next_source += 1;
        self.wpm = wpm;
        self.last_character = Some(Instant::now());
        self.word_complete = false;
        self.update_callsigns();
        self.draw()
    }

    pub fn replace(&mut self, start: u64, end: u64, replacement: &str) -> io::Result<()> {
        if self.replace_text(start, end, replacement) {
            self.update_callsigns();
            self.draw()?;
        }
        Ok(())
    }

    pub fn pending(&mut self, start: u64, end: u64) -> io::Result<()> {
        if self.mark_pending(start, end) {
            self.update_callsigns();
            self.draw()?;
        }
        Ok(())
    }

    pub fn uncorrected(&mut self, start: u64, end: u64) -> io::Result<()> {
        let mut changed = false;
        for (source, _, style) in &mut self.text {
            if (start..end).contains(source) && *style == TextStyle::Pending {
                *style = TextStyle::Normal;
                changed = true;
            }
        }
        if changed {
            self.update_callsigns();
            self.draw()?;
        }
        Ok(())
    }

    fn mark_pending(&mut self, start: u64, end: u64) -> bool {
        let mut changed = false;
        for (source, _, style) in &mut self.text {
            if (start..end).contains(source) && *style != TextStyle::Pending {
                *style = TextStyle::Pending;
                changed = true;
            }
        }
        changed
    }

    fn replace_text(&mut self, start: u64, end: u64, replacement: &str) -> bool {
        let Some(last_source) = end.checked_sub(1).filter(|_| start < end) else {
            return false;
        };
        let first = self.text.iter().position(|(source, _, _)| *source == start);
        let last = self
            .text
            .iter()
            .position(|(source, _, _)| *source == last_source);
        if let (Some(first), Some(last)) = (first, last) {
            if first > last {
                return false;
            }
            let original: String = self.text.range(first..=last).map(|(_, c, _)| c).collect();
            if let Some(database) = &self.callsigns {
                let is_token = |c: char| c.is_ascii_alphanumeric() || c == '/';
                let old_name = original
                    .split(|c: char| !is_token(c))
                    .find(|token| database.lookup(token).is_some())
                    .map(str::to_owned);
                let new_name = replacement
                    .split(|c: char| !is_token(c))
                    .find(|token| database.lookup(token).is_some())
                    .map(str::to_owned);
                if let (Some(old_name), Some(new_name)) = (old_name, new_name) {
                    if !old_name.eq_ignore_ascii_case(&new_name) {
                        self.callsign_corrections.retain(|(old, _)| {
                            !old.eq_ignore_ascii_case(&old_name)
                        });
                        self.callsign_corrections.push((old_name, new_name));
                    }
                }
            }
            let marked = mark_changed_words(&original, replacement);
            self.text.drain(first..=last);
            for (offset, (character, changed)) in marked.into_iter().enumerate() {
                let style = if changed {
                    TextStyle::Changed
                } else {
                    TextStyle::Normal
                };
                self.text.insert(first + offset, (start, character, style));
            }
            while self.text.len() > HISTORY_LIMIT {
                self.text.pop_front();
            }
            return true;
        }
        let mut changed = false;
        for (source, _, style) in &mut self.text {
            if (start..end).contains(source) && *style == TextStyle::Pending {
                *style = TextStyle::Normal;
                changed = true;
            }
        }
        changed
    }

    pub fn level(
        &mut self,
        level: f64,
        window_peak: f64,
        tone: bool,
        samples: &[(Instant, f64)],
    ) -> io::Result<()> {
        self.update_level(level, window_peak, Instant::now());
        self.receiving_tone = tone && !self.transmitting;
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

    fn update_signal_history(&mut self, samples: &[(Instant, f64)]) {
        for &sample in samples {
            if self.signal_history_since.is_some_and(|since| sample.0 <= since) {
                continue;
            }
            self.signal_history.push_back(sample);
            if self.signal_history.len() > SIGNAL_SAMPLES {
                self.signal_history.pop_front();
            }
        }
    }

    fn update_level(&mut self, level: f64, window_peak: f64, now: Instant) {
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

    fn update_ollama_status(&mut self, status: Status) {
        self.ollama = Some(status);
    }

    fn draw(&self) -> io::Result<()> {
        let (columns, rows) = terminal_size();
        let mut frame = Vec::new();
        self.render(&mut frame, columns, rows)?;
        let stdout = io::stdout();
        let mut output = stdout.lock();
        output.write_all(&frame)?;
        output.flush()
    }

    fn render(&self, output: &mut impl Write, columns: usize, rows: usize) -> io::Result<()> {
        let width = columns.saturating_sub(1).max(1);
        let input_rows = if self.input.is_none() || rows < 3 {
            0
        } else if columns >= 36 && rows >= 5 + if self.callsigns_enabled { 4 } else { 0 } {
            2
        } else {
            1
        };
        let graph_rows = SIGNAL_GRAPH_ROWS * usize::from(
            columns >= 52
                && rows >= 3 + SIGNAL_GRAPH_ROWS + input_rows
                    + if self.callsigns_enabled { 4 } else { 0 },
        );
        let separator_rows =
            usize::from(self.callsigns_enabled && rows >= 4 + input_rows + graph_rows);
        let info_rows = if self.callsigns_enabled {
            rows.saturating_sub(2 + input_rows + graph_rows + separator_rows).min(CALLSIGN_ROWS)
        } else {
            0
        };
        let height = rows
            .saturating_sub(1 + graph_rows + info_rows + separator_rows + input_rows)
            .max(1);
        let ai = self.ollama.filter(|_| width >= 5);
        let ai_width = if ai.is_some() { 5 } else { 0 };
        let status_limit = width.saturating_sub(ai_width);
        write!(output, "\x1b[H\x1b[2J")?;
        if columns < 60 || (columns < 75 && self.mycallsign.is_some()) {
            let radio = self.radio_frequency
                .map(|value| format!(
                    "RF: {} S. {}",
                    value.map(format_radio_frequency).unwrap_or_else(|| "?".into()),
                    format_radio_strength(self.radio_strength),
                ))
                .unwrap_or_default();
            let make_status = |radio: &str| format!(
                "{}{}{}: {} Hz NR: {} WPM: {}",
                self.mycallsign.as_ref().map(|call| format!("{call} ")).unwrap_or_default(),
                if radio.is_empty() { String::new() } else { format!("{radio}  ") },
                if self.radio_frequency.is_some() { "Tone" } else { "Freq" },
                self.frequency,
                if self.noise_filter { "ON " } else { "OFF" },
                self.wpm,
            );
            let mut status = make_status(&radio);
            let base_width: usize = status.chars().map(|c| c.width().unwrap_or(0)).sum();
            let audio_width = if graph_rows == 0 && base_width + 2 + METER_WIDTH <= status_limit {
                2 + METER_WIDTH
            } else {
                0
            };
            if !radio.is_empty() && base_width + 1 + RADIO_METER_WIDTH + audio_width <= status_limit {
                status = make_status(&format!("{radio} {}", radio_meter(self.radio_strength)));
            }
            let mut status_width = 0;
            let status: String = status
                .chars()
                .take_while(|character| {
                    status_width += character.width().unwrap_or(0);
                    status_width <= status_limit
                })
                .collect();
            let used: usize = status.chars().map(|c| c.width().unwrap_or(0)).sum();
            write!(output, "{status}")?;
            let mut line = StatusLine::new(
                output,
                status_limit.saturating_sub(used),
            );
            line.remaining += ai_width;
            if let Some(status) = ai {
                write_ai_indicator(&mut line, status.phase)?;
            }
            if graph_rows == 0 {
                line.write("  ", style::RESET)?;
                write_meter(&mut line, self.level, self.peak)?;
            }
        } else {
            let mut status = StatusLine::new(output, status_limit);
            if let Some(callsign) = &self.mycallsign {
                status.write(callsign, style::OWN_CALLSIGN)?;
                status.write("  ", style::DIM)?;
            }
            if let Some(frequency) = self.radio_frequency {
                status.write("RF ", style::LABEL)?;
                status.write(
                    &frequency.map(format_radio_frequency).unwrap_or_else(|| "?".into()),
                    style::BOLD,
                )?;
                status.write("  ", style::DIM)?;
                status.write("S. ", style::LABEL)?;
                status.write(&format_radio_strength(self.radio_strength), style::OK)?;
                let tail = format!(
                    "  Tone {} Hz  NR OFF  WPM {}",
                    self.frequency, self.wpm,
                );
                let tail_width: usize =
                    tail.chars().map(|c| c.width().unwrap_or(0)).sum::<usize>() + 4;
                let audio_width = if graph_rows == 0 && status.remaining >= tail_width + 2 + METER_WIDTH {
                    2 + METER_WIDTH
                } else {
                    0
                };
                if status.remaining >= 1 + RADIO_METER_WIDTH + tail_width + audio_width {
                    status.write(" ", style::DIM)?;
                    status.write(&radio_meter(self.radio_strength), style::OK)?;
                }
                status.write("  ", style::DIM)?;
            }
            status.write(
                if self.radio_frequency.is_some() { "Tone " } else { "Freq " },
                style::LABEL,
            )?;
            status.write(&format!("{} Hz", self.frequency), style::BOLD)?;
            status.write("  ", style::DIM)?;
            status.write("NR ", style::LABEL)?;
            status.write(
                if self.noise_filter { "ON" } else { "OFF" },
                if self.noise_filter {
                    style::OK
                } else {
                    style::RESET
                },
            )?;
            if self.noise_filter {
                status.write(" ", style::DIM)?;
            }
            status.write("  ", style::DIM)?;
            status.write("WPM ", style::LABEL)?;
            status.write(&self.wpm.to_string(), style::BOLD)?;
            status.remaining += ai_width;
            if let Some(ollama) = ai {
                write_ai_indicator(&mut status, ollama.phase)?;
            }
            if self.transmitting {
                status.write("  TX", style::TRANSMIT)?;
            }
            if graph_rows == 0 {
                status.write("  ", style::DIM)?;
                write_meter(&mut status, self.level, self.peak)?;
            }
        }
        if graph_rows > 0 {
            write!(output, "\x1b[2;1H")?;
            let mut line = StatusLine::new(output, width);
            let graph_width = width.saturating_sub(8 + METER_WIDTH + 1).min(SIGNAL_SAMPLES);
            let graph = signal_graph(&self.signal_history, Instant::now(), graph_width);
            line.write("AUDIO ", style::ACCENT)?;
            line.write("● ", if self.transmitting {
                style::ERROR
            } else if self.receiving_tone {
                style::OK
            } else {
                style::MUTED
            })?;
            write_meter(&mut line, self.level, self.peak)?;
            line.write(" ", style::DIM)?;
            line.write(&graph, style::ACCENT)?;
        }
        let mut cache_lines = Vec::new();
        if self.recent_callsigns.is_empty() {
            let info: Vec<_> = if self.callsign_error.is_some() && self.callsign_info.len() >= 2 {
                vec![&self.callsign_info[1], &self.callsign_info[0]]
            } else {
                self.callsign_info.iter().collect()
            };
            for text in info {
                let mut row = String::new();
                let mut row_width = 0;
                for character in text.chars() {
                    let character = if character.is_control() { '?' } else { character };
                    let char_width = character.width().unwrap_or(0);
                    if row_width + char_width > width {
                        cache_lines.push(std::mem::take(&mut row));
                        row_width = 0;
                    }
                    row.push(character);
                    row_width += char_width;
                }
                cache_lines.push(row);
            }
        }
        for index in 0..info_rows {
            write!(output, "\x1b[{};1H", index + graph_rows + 2)?;
            let mut line = StatusLine::new(output, width);
            let slot_offset = info_rows.saturating_sub(self.recent_callsigns.len());
            let slot = index.checked_sub(slot_offset);
            let entry = if self.callsign_error.is_some() && index == 0 {
                self.recent_callsigns.last()
            } else {
                let first = self.recent_callsigns.len().saturating_sub(info_rows);
                slot.and_then(|slot| self.recent_callsigns.get(first + slot))
            };
            if index == 0 {
                if let Some(error) = &self.callsign_error {
                    let message = if self.callsigns.is_some() {
                        if let Some((_, info)) = entry {
                            format!("CTY! {info} · {error}")
                        } else {
                            format!("CTY! {error}")
                        }
                    } else {
                        format!("CTY: {error}")
                    };
                    line.write(&message, style::ERROR)?;
                    continue;
                }
            }
            if let Some((name, info)) = entry {
                if let Some(details) = info.strip_prefix(name) {
                    line.write(name, style::OK)?;
                    line.write(details, style::RESET)?;
                } else {
                    line.write(info, style::RESET)?;
                }
            } else if self.recent_callsigns.is_empty() {
                let offset = usize::from(self.callsign_error.is_some());
                if let Some(text) = index.checked_sub(offset).and_then(|i| cache_lines.get(i)) {
                    line.write(text, style::HINT)?;
                }
            }
        }
        if separator_rows > 0 {
            write!(output, "\x1b[{};1H", graph_rows + info_rows + 2)?;
            let mut line = StatusLine::new(output, width);
            line.write("─ RX / TX ", style::LABEL)?;
            line.write(&"─".repeat(width.saturating_sub(10)), style::RULE)?;
        }
        write!(output, "\x1b[{};1H", graph_rows + info_rows + separator_rows + 2)?;

        if self.help_visible {
            for (index, text) in [
                "Commands (type to close):",
                "/CLEAR       Clear RX/TX text",
                "/CLEAR CALLS Clear callsigns",
                "/CLEAR AUDIO Clear audio graph",
                "/REDRAW      Redraw the screen",
                "/HELP        Show this help",
                "//text       Transmit /text",
                "F1..F12      Insert a macro (see [macros] in the config)",
                "Esc          Stop the transmission in progress",
            ].iter().take(height).enumerate() {
                write!(output, "\x1b[{};1H", graph_rows + info_rows + separator_rows + 2 + index)?;
                StatusLine::new(output, width).write(text, style::LABEL)?;
            }
        } else {
            let mut row_starts = VecDeque::from([0]);
            let mut column = 0;
            for (index, (_, character, _)) in self.text.iter().enumerate() {
                if *character == '\n' {
                    row_starts.push_back(index + 1);
                    column = 0;
                } else {
                    if column >= width {
                        row_starts.push_back(index);
                        column = 0;
                    }
                    column += character.width().unwrap_or(0).max(1);
                }
                if row_starts.len() > height {
                    row_starts.pop_front();
                }
            }
            let start = *row_starts.front().unwrap_or(&0);
            let mut current_code = style::RESET;
            let mut column = 0;
            for (index, (_, character, style)) in self.text.iter().skip(start).enumerate() {
                if *character == '\n' {
                    write!(output, "\r\n")?;
                    column = 0;
                    continue;
                }
                if column >= width {
                    write!(output, "\r\n")?;
                    column = 0;
                }
                let green = self
                    .callsign_marks
                    .get(start + index)
                    .copied()
                    .unwrap_or(false)
                    && !matches!(*style, TextStyle::Pending | TextStyle::Transmitted | TextStyle::Sending);
                let code = if green {
                    style::OK
                } else {
                    match style {
                        TextStyle::Normal => style::RESET,
                        TextStyle::Pending => style::PENDING,
                        TextStyle::Changed => style::CHANGED,
                        TextStyle::Transmitted => style::TRANSMITTED,
                        TextStyle::Sending => style::SENDING,
                    }
                };
                if code != current_code {
                    write!(output, "{code}")?;
                    current_code = code;
                }
                write!(output, "{character}")?;
                column += character.width().unwrap_or(0).max(1);
            }
            if current_code != style::RESET {
                write!(output, "{}", style::RESET)?;
            }
        }
        if input_rows > 0 {
            if input_rows == 2 {
                write!(output, "\x1b[{};1H", rows - 1)?;
                let mut header = StatusLine::new(output, width);
                let title = "╭─ TRANSMIT ";
                let action = "[ ENTER ↵ ]";
                let title_width: usize = title.chars().map(|c| c.width().unwrap_or(0)).sum();
                let action_width: usize = action.chars().map(|c| c.width().unwrap_or(0)).sum();
                header.write(title, style::TRANSMIT)?;
                header.write(
                    &"─".repeat(width.saturating_sub(title_width + action_width + 1)),
                    style::BORDER,
                )?;
                header.write(" ", style::RESET)?;
                header.write(action, style::ACCENT)?;
            }
            write!(output, "\x1b[{};1H", rows)?;
            let prompt = if input_rows == 2 { "╰─❯ " } else { "TX❯ " };
            let prompt_width: usize = prompt.chars().map(|c| c.width().unwrap_or(0)).sum();
            let mut line = StatusLine::new(output, width);
            line.write(prompt, style::TRANSMIT)?;
            let available = width.saturating_sub(prompt_width);
            if let Some(error) = &self.input_error {
                line.write(error, style::ERROR_TEXT)?;
            } else if let Some(input) = &self.input {
                let cursor = self.input_cursor.min(input.len());
                let skip = cursor.saturating_sub(available.saturating_sub(1));
                let end = (skip + available).min(input.len());
                write!(line.output, "{}", &input[skip..end])?;
                let column = (prompt_width + cursor - skip + 1).min(columns.max(1));
                write!(output, "\x1b[{rows};{column}H")?;
            }
        }
        Ok(())
    }
}

struct StatusLine<'a, W> {
    output: &'a mut W,
    remaining: usize,
}

impl<'a, W: Write> StatusLine<'a, W> {
    fn new(output: &'a mut W, width: usize) -> Self {
        Self {
            output,
            remaining: width,
        }
    }

    fn write(&mut self, text: &str, style: &str) -> io::Result<()> {
        let visible: String = text
            .chars()
            .take_while(|character| {
                let width = character.width().unwrap_or(0);
                if width > self.remaining {
                    return false;
                }
                self.remaining -= width;
                true
            })
            .collect();
        if !visible.is_empty() {
            write!(self.output, "{style}{visible}\x1b[0m")?;
        }
        Ok(())
    }
}

fn write_ai_indicator<W: Write>(status: &mut StatusLine<'_, W>, phase: Phase) -> io::Result<()> {
    status.write(" AI ", style::DIM)?;
    status.write("●", match phase {
        Phase::Working => style::OK,
        Phase::Waiting | Phase::Ready => style::MUTED,
        Phase::Incomplete | Phase::Invalid | Phase::Error => style::ERROR,
    })
}

fn write_meter<W: Write>(status: &mut StatusLine<'_, W>, level: f64, peak: f64) -> io::Result<()> {
    for (index, cell) in level_meter(level, peak).chars().enumerate() {
        let (text, style) = match cell {
            '│' => ("┃", PEAK_STYLE),
            '░' => (" ", style::METER_EMPTY),
            _ if index >= 14 => ("█", style::METER_HIGH),
            _ if index >= 10 => ("█", style::METER_MID),
            _ => ("█", style::METER_LOW),
        };
        status.write(text, style)?;
    }
    Ok(())
}

fn signal_graph(history: &VecDeque<(Instant, f64)>, now: Instant, width: usize) -> String {
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let mut columns = vec![None; width];
    for &(time, level) in history {
        let age = now.saturating_duration_since(time).as_millis() / SIGNAL_INTERVAL.as_millis();
        if age >= width as u128 {
            continue;
        }
        let normalized = if level > 0.0 {
            ((20.0 * level.log10() + 60.0) / 60.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let height = (normalized * (BARS.len() - 1) as f64).round() as usize;
        columns[width - 1 - age as usize] = Some(height);
    }
    let mut previous = None;
    for column in 0..width {
        if let Some(height) = columns[column] {
            if let Some((index, previous_height)) = previous {
                let distance = column - index;
                for offset in 1..distance {
                    columns[index + offset] = Some(
                        (previous_height * (distance - offset) + height * offset + distance / 2)
                            / distance,
                    );
                }
            }
            previous = Some((column, height));
        }
    }
    columns
        .into_iter()
        .map(|height| height.map_or(' ', |height| BARS[height]))
        .collect()
}

fn level_meter(level: f64, peak: f64) -> String {
    fn cells(level: f64) -> usize {
        if level <= 0.0 {
            return 0;
        }
        (((20.0 * level.log10() + 60.0) / 60.0).clamp(0.0, 1.0) * METER_WIDTH as f64).ceil()
            as usize
    }

    let active = cells(level);
    let peak = cells(peak);
    (0..METER_WIDTH)
        .map(|index| {
            if peak > 0 && index == peak - 1 {
                '│'
            } else if index < active {
                '█'
            } else {
                '░'
            }
        })
        .collect()
}

fn mark_changed_words(original: &str, replacement: &str) -> Vec<(char, bool)> {
    let before: Vec<&str> = original.split_whitespace().collect();
    let after: Vec<&str> = replacement.split_whitespace().collect();
    let mut lengths = vec![vec![0usize; after.len() + 1]; before.len() + 1];
    for i in (0..before.len()).rev() {
        for j in (0..after.len()).rev() {
            lengths[i][j] = if before[i] == after[j] {
                1 + lengths[i + 1][j + 1]
            } else {
                lengths[i + 1][j].max(lengths[i][j + 1])
            };
        }
    }
    let mut unchanged = vec![false; after.len()];
    let (mut i, mut j) = (0, 0);
    while i < before.len() && j < after.len() {
        if before[i] == after[j] {
            unchanged[j] = true;
            i += 1;
            j += 1;
        } else if lengths[i + 1][j] >= lengths[i][j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    let mut word = 0;
    let mut in_word = false;
    replacement
        .chars()
        .map(|character| {
            if character.is_whitespace() {
                if in_word {
                    word += 1;
                    in_word = false;
                }
                (character, false)
            } else {
                in_word = true;
                (character, !unchanged[word])
            }
        })
        .collect()
}

#[repr(C)]
struct WindowSize {
    rows: u16,
    columns: u16,
    xpixel: u16,
    ypixel: u16,
}

fn terminal_size() -> (usize, usize) {
    unsafe extern "C" {
        fn ioctl(fd: i32, request: usize, ...) -> i32;
    }
    const TIOCGWINSZ: usize = 0x5413;
    let mut size = WindowSize {
        rows: 0,
        columns: 0,
        xpixel: 0,
        ypixel: 0,
    };
    // Linux TIOCGWINSZ writes a winsize structure for the stdout terminal.
    let result = unsafe { ioctl(1, TIOCGWINSZ, &mut size) };
    if result == 0 && size.columns >= 2 && size.rows >= 2 {
        (usize::from(size.columns), usize::from(size.rows))
    } else {
        (80, 24)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clear_text_preserves_callsigns_and_rejects_stale_corrections() {
        let mut display = Display::new(true, 600.0);
        display.text.extend("OLD".chars().enumerate().map(|(i, c)| {
            (i as u64, c, TextStyle::Pending)
        }));
        display.next_source = 3;
        display.recent_callsigns.push(("IZ1ABC".into(), "info".into()));
        display.noise_filter = true;
        display.screen_command(ScreenCommand::Clear);
        assert!(display.text.is_empty());
        assert_eq!(display.recent_callsigns.len(), 1);
        assert!(display.noise_filter);
        assert_eq!(display.next_source, 3);

        display.text.push_back((3, 'N', TextStyle::Normal));
        assert!(!display.replace_text(0, 3, "OLD AGAIN"));
        assert_eq!(display.text.iter().map(|(_, c, _)| c).collect::<String>(), "N");
    }

    #[test]
    fn cleared_callsigns_do_not_return_until_received_again() {
        let mut display = Display::new(true, 600.0);
        display.enable_callsigns();
        display.callsigns = Some(Database::parse("Italy:15:28:EU:42:-12:-1:I:IZ;").unwrap());
        for c in "IZ1ABC ".chars() {
            display.text.push_back((display.next_source, c, TextStyle::Normal));
            display.next_source += 1;
        }
        display.update_callsigns();
        assert_eq!(display.recent_callsigns.len(), 1);
        display.screen_command(ScreenCommand::ClearCalls);
        display.update_callsigns();
        assert!(display.recent_callsigns.is_empty());
        assert!(display.replace_text(0, 6, "IZ1XYZ"));
        display.update_callsigns();
        assert!(display.recent_callsigns.is_empty());

        for c in " IZ1ABC ".chars() {
            display.text.push_back((display.next_source, c, TextStyle::Normal));
            display.next_source += 1;
        }
        display.update_callsigns();
        assert_eq!(display.recent_callsigns[0].0, "IZ1ABC");
    }

    #[test]
    fn clear_audio_drops_queued_samples_without_resetting_meter() {
        let mut display = Display::new(false, 600.0);
        let old = Instant::now();
        display.signal_history.push_back((old, 0.3));
        display.level = 0.4;
        display.peak = 0.5;
        display.screen_command(ScreenCommand::ClearAudio);
        display.update_signal_history(&[(old, 0.3)]);
        assert!(display.signal_history.is_empty());
        assert_eq!(display.level, 0.4);
        assert_eq!(display.peak, 0.5);
        let new = display.signal_history_since.unwrap() + Duration::from_millis(1);
        display.update_signal_history(&[(new, 0.2)]);
        assert_eq!(display.signal_history.len(), 1);
    }

    #[test]
    fn help_overlay_preserves_received_text_and_is_dismissed_by_typing() {
        let mut display = Display::new(false, 600.0);
        display.enable_input();
        display.text.push_back((0, 'X', TextStyle::Normal));
        display.screen_command(ScreenCommand::Help);
        let mut output = Vec::new();
        display.render(&mut output, 100, 15).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("/CLEAR CALLS"));
        assert!(output.contains("/CLEAR AUDIO"));
        assert!(output.contains("/REDRAW"));
        assert!(output.contains("//text"));
        assert_eq!(display.text.len(), 1);
        display.input("C", 1, None).unwrap();
        assert!(!display.help_visible);
        assert_eq!(display.text.len(), 1);
    }

    #[test]
    fn incomplete_reply_preserves_source_ids_for_overlapping_corrections() {
        let mut display = Display::new(true, 600.0);
        display.text.extend(
            "CQ TEST "
                .chars()
                .enumerate()
                .map(|(i, c)| (i as u64, c, TextStyle::Pending)),
        );
        display.uncorrected(0, 3).unwrap();
        assert!(matches!(display.text[0], (0, 'C', TextStyle::Normal)));
        assert!(matches!(display.text[2], (2, ' ', TextStyle::Normal)));
        assert!(matches!(display.text[3], (3, 'T', TextStyle::Pending)));
        assert!(display.replace_text(3, 8, "CQ "));
        let text: String = display.text.iter().map(|(_, c, _)| c).collect();
        assert_eq!(text, "CQ CQ ");
    }

    #[test]
    fn ollama_indicator_shows_warnings_on_compact_and_wide_terminals() {
        let mut display = Display::new(true, 600.0);
        for phase in [Phase::Incomplete, Phase::Invalid, Phase::Error] {
            display.update_ollama_status(Status { phase });
            for width in [40, 80] {
                let mut output = Vec::new();
                display.render(&mut output, width, 4).unwrap();
                let output = String::from_utf8(output).unwrap();
                assert!(output.contains(" AI \x1b[0m\x1b[1;91m●"));
                assert!(!output.contains("Ollama!"));
                assert!(!output.contains('\u{1f4a1}'));
                assert!(output.contains("Freq"));
            }
        }
    }

    #[test]
    fn last_letter_of_a_word_stays_bold_through_the_space() {
        let mut display = Display::new(false, 600.0);
        display.transmit_start("A B").unwrap();
        let render = |display: &Display| {
            let mut output = Vec::new();
            display.render(&mut output, 80, 5).unwrap();
            String::from_utf8(output).unwrap()
        };
        display.transmitted('A').unwrap();
        display.transmitted(' ').unwrap();
        let during = render(&display);
        assert!(during.contains("\x1b[1;38;5;198mA\x1b[0;95m B"), "{during:?}");
        display.transmitted('B').unwrap();
        let after = render(&display);
        assert!(after.contains("\x1b[0;95mA \x1b[1;38;5;198mB"), "{after:?}");
    }

    #[test]
    fn whole_message_is_shown_and_only_the_current_character_is_bold() {
        let mut display = Display::new(false, 600.0);
        display.transmit_start("CQ DE").unwrap();
        let render = |display: &Display| {
            let mut output = Vec::new();
            display.render(&mut output, 80, 5).unwrap();
            String::from_utf8(output).unwrap()
        };
        let before = render(&display);
        assert!(before.contains("\x1b[0;95mCQ DE"), "{before:?}");
        assert!(!before.contains("38;5;198"));
        display.transmitted('C').unwrap();
        display.transmitted('Q').unwrap();
        let during = render(&display);
        assert!(during.contains("\x1b[0;95mC\x1b[1;38;5;198mQ\x1b[0;95m DE"), "{during:?}");
        display.transmit_end().unwrap();
        assert!(!render(&display).contains("38;5;198"));
    }

    #[test]
    fn transmitted_text_preserves_source_ranges_and_its_colour() {
        let mut display = Display::new(true, 600.0);
        display.text.extend(
            "RX".chars()
                .enumerate()
                .map(|(i, c)| (i as u64, c, TextStyle::Normal)),
        );
        display.next_source = 2;
        display.push_transmitted(' ');
        display.push_transmitted('T');
        display.push_transmitted('X');
        display.push_transmitted(' ');
        for entry in display.text.iter_mut().filter(|e| e.0 == u64::MAX) {
            entry.2 = TextStyle::Transmitted;
        }
        display.text.push_back((2, 'R', TextStyle::Normal));
        display.text.push_back((3, 'X', TextStyle::Normal));
        assert!(display.replace_text(0, 2, "OK"));
        assert!(display.replace_text(2, 4, "CQ"));
        let text: String = display.text.iter().map(|(_, c, _)| c).collect();
        assert_eq!(text, "OK TX CQ");
        let mut output = Vec::new();
        display.render(&mut output, 80, 5).unwrap();
        assert!(String::from_utf8(output)
            .unwrap()
            .contains("\x1b[0;95m TX \x1b[0;96mCQ"));
    }

    #[test]
    fn input_has_a_framed_console_when_space_allows() {
        let mut display = Display::new(false, 600.0);
        display.enable_input();
        display.input = Some("CQ TEST".into());
        let mut output = Vec::new();
        display.render(&mut output, 80, 6).unwrap();
        let rendered = String::from_utf8(output).unwrap();
        assert!(rendered.contains("\x1b[5;1H\x1b[1;95m╭─ TRANSMIT "));
        assert!(rendered.contains("[ ENTER ↵ ]"));
        assert!(rendered.contains("\x1b[6;1H\x1b[1;95m╰─❯ \x1b[0mCQ TEST"));
    }

    #[test]
    fn input_cursor_remains_visible_when_text_scrolls() {
        let mut display = Display::new(false, 600.0);
        display.enable_input();
        display.input = Some("ABCDEFGHIJ".into());
        for (cursor, visible, column) in [(0, "ABCDEFG", 5), (5, "ABCDEFG", 10), (10, "EFGHIJ", 11)] {
            display.input_cursor = cursor;
            let mut output = Vec::new();
            display.render(&mut output, 12, 4).unwrap();
            let output = String::from_utf8(output).unwrap();
            assert!(output.contains(&format!("TX❯ \x1b[0m{visible}")));
            assert!(output.ends_with(&format!("\x1b[4;{column}H")));
        }

        display.input = Some("A".repeat(80));
        display.input_cursor = 80;
        let mut output = Vec::new();
        display.render(&mut output, 40, 6).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("╰─❯ \x1b[0m"));
        assert!(output.ends_with("\x1b[6;39H"));
    }

    #[test]
    fn framed_input_keeps_received_text_and_errors_visible() {
        let mut display = Display::new(false, 600.0);
        display.enable_callsigns();
        display.enable_input();
        display.text.push_back((0, 'E', TextStyle::Normal));
        display.input_error = Some("TX error".into());
        let mut output = Vec::new();
        display.render(&mut output, 80, 9).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("\x1b[6;1HE"));
        assert!(output.contains("\x1b[8;1H\x1b[1;95m╭─ TRANSMIT "));
        assert!(output.contains("\x1b[9;1H\x1b[1;95m╰─❯ \x1b[0m\x1b[0;91mTX error"));
    }

    #[test]
    fn transmit_starts_and_ends_on_separate_lines() {
        let mut display = Display::new(false, 600.0);
        display.enable_input();
        display.text.extend("RX".chars().map(|c| (0, c, TextStyle::Normal)));

        display.transmit_start("TX").unwrap();
        display.transmitted('T').unwrap();
        display.transmitted('X').unwrap();
        display.transmit_end().unwrap();

        let text: String = display.text.iter().map(|(_, c, _)| c).collect();
        assert_eq!(text, "RX\nTX\n");
    }

    #[test]
    fn callsign_highlighting_respects_pending_and_rechecks_corrections() {
        let mut display = Display::new(true, 600.0);
        display.enable_callsigns();
        display.callsigns = Some(Database::parse("Italy:15:28:EU:42.0:-12.0:-1:I:I,IZ;").unwrap());
        display.text.extend(
            "CQ IZ1ABC "
                .chars()
                .enumerate()
                .map(|(i, c)| (i as u64, c, TextStyle::Normal)),
        );
        display.update_callsigns();
        let mut bytes = Vec::new();
        display.render(&mut bytes, 100, 4).unwrap();
        let output = String::from_utf8(bytes).unwrap();
        assert!(output.contains(concat!(
            "\x1b[1;92mIZ1ABC\x1b[0m\x1b[0m · Italy · EU · CQ 15 · ",
            "ITU 28 · lat 42.0 lon E +12.00 · UTC+1.0"
        )));
        assert!(output.ends_with("CQ \x1b[1;92mIZ1ABC\x1b[0m "));
        display.callsign_error = Some("download fallito".into());
        let mut bytes = Vec::new();
        display.render(&mut bytes, 100, 4).unwrap();
        let output = String::from_utf8(bytes).unwrap();
        assert!(output.contains("CTY! IZ1ABC · Italy"));
        assert!(output.contains("\x1b[1;91mCTY! "));
        assert!(output.contains("download fallito"));
        display.callsign_error = None;

        assert!(display.mark_pending(3, 9));
        display.update_callsigns();
        let mut bytes = Vec::new();
        display.render(&mut bytes, 100, 4).unwrap();
        assert!(String::from_utf8(bytes)
            .unwrap()
            .ends_with("CQ \x1b[1;93mIZ1ABC\x1b[0m "));

        assert!(display.replace_text(3, 9, "IZ1XYZ"));
        display.update_callsigns();
        let mut bytes = Vec::new();
        display.render(&mut bytes, 100, 4).unwrap();
        assert!(String::from_utf8(bytes)
            .unwrap()
            .ends_with("CQ \x1b[1;92mIZ1XYZ\x1b[0m "));
    }

    #[test]
    fn incomplete_callsign_is_not_validated_until_idle_or_end() {
        let mut display = Display::new(false, 600.0);
        display.enable_callsigns();
        display.callsigns = Some(Database::parse("Italy:15:28:EU:42:-12:-1:I:IZ;").unwrap());
        display.text.extend(
            "IZ1ABC"
                .chars()
                .enumerate()
                .map(|(i, c)| (i as u64, c, TextStyle::Normal)),
        );
        display.update_callsigns();
        assert!(!display.callsign_marks.iter().any(|marked| *marked));
        assert!(display.recent_callsigns.is_empty());
        display.word_complete = true;
        display.update_callsigns();
        assert!(display.callsign_marks.iter().all(|marked| *marked));
        assert_eq!(display.recent_callsigns.len(), 1);
    }

    #[test]
    fn cache_details_wrap_and_disappear_when_callsign_arrives() {
        let mut display = Display::new(false, 600.0);
        display.enable_callsigns();
        let path = format!("/tmp/{}END", "x".repeat(45));
        display.callsign_info = vec![
            "CTY updated: 2026-11-30 19:00".into(),
            format!("CTY file: {path}"),
        ];
        let mut output = Vec::new();
        display.render(&mut output, 40, 8).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("CTY updated: 2026-11-30 19:00"));
        let (_, after_first) = output.split_once("\x1b[3;1H").unwrap();
        let (first, after_second) = after_first.split_once("\x1b[4;1H").unwrap();
        let (second, _) = after_second.split_once("\x1b[5;1H").unwrap();
        let path_text = format!("{first}{second}")
            .replace("\x1b[3;2m", "")
            .replace("\x1b[0m", "");
        assert_eq!(path_text, format!("CTY file: {path}"));
        assert!(!output.contains("Waiting for callsigns"));

        display.callsign_error = Some("download failed".into());
        let mut output = Vec::new();
        display.render(&mut output, 40, 8).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("CTY: download failed"));
        assert!(output.contains("CTY file: /tmp/"));

        display.callsign_error = None;
        display.callsigns = Some(Database::parse("Italy:15:28:EU:42:-12:-1:I:IZ;").unwrap());
        display.text.extend(
            "IZ1ABC ".chars().enumerate().map(|(i, c)| (i as u64, c, TextStyle::Normal)),
        );
        display.update_callsigns();
        let mut output = Vec::new();
        display.render(&mut output, 80, 8).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("IZ1ABC"));
        assert!(!output.contains("CTY updated:"));
        assert!(!output.contains("CTY file:"));
    }

    #[test]
    fn shows_three_most_recent_distinct_callsigns_and_revises_them() {
        let mut display = Display::new(true, 600.0);
        display.enable_callsigns();
        display.callsigns = Some(Database::parse("Italy:15:28:EU:42:-12:-1:I:IZ;").unwrap());
        let text = "IZ1AAA IZ1BBB IZ1CCC IZ1BBB IZ1DDD ";
        display.text.extend(
            text.chars()
                .enumerate()
                .map(|(i, c)| (i as u64, c, TextStyle::Normal)),
        );
        display.update_callsigns();
        let names = |display: &Display| {
            display
                .recent_callsigns
                .iter()
                .map(|(name, _)| name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&display), ["IZ1CCC", "IZ1BBB", "IZ1DDD"]);
        let mut bytes = Vec::new();
        display.render(&mut bytes, 120, 8).unwrap();
        let rendered = String::from_utf8(bytes).unwrap();
        for (row, name) in [(3, "IZ1CCC"), (4, "IZ1BBB"), (5, "IZ1DDD")] {
            assert!(rendered.contains(&format!("\x1b[{row};1H\x1b[1;92m{name}")));
        }
        assert!(rendered.contains("\x1b[6;1H\x1b[0;36m─ RX / TX "));
        assert!(rendered.contains("\x1b[7;1H"));

        let mut bytes = Vec::new();
        display.render(&mut bytes, 120, 5).unwrap();
        let rendered = String::from_utf8(bytes).unwrap();
        assert!(rendered.contains("\x1b[2;1H\x1b[1;92mIZ1BBB"));
        assert!(rendered.contains("\x1b[3;1H\x1b[1;92mIZ1DDD"));
        assert!(!rendered.contains("\x1b[1;92mIZ1CCC\x1b[0m\x1b[0m · Italy"));
        assert!(rendered.contains("\x1b[4;1H\x1b[0;36m─ RX / TX "));

        let start = text.find("IZ1DDD").unwrap() as u64;
        assert!(display.mark_pending(start, start + 6));
        display.update_callsigns();
        assert_eq!(names(&display), ["IZ1CCC", "IZ1BBB", "IZ1DDD"]);
        assert!(display.replace_text(start, start + 6, "IZ1EEE"));
        display.update_callsigns();
        assert_eq!(names(&display), ["IZ1CCC", "IZ1BBB", "IZ1EEE"]);
    }

    #[test]
    fn repeated_callsign_reappears_and_moves_to_newest_row() {
        let mut display = Display::new(true, 600.0);
        display.enable_callsigns();
        display.callsigns = Some(Database::parse(
            "India:22:41:AS:20:-77:-5.5:VU:VU;Italy:15:28:EU:42:-12:-1:I:IZ;",
        ).unwrap());
        let mut source = 0;
        let mut append = |display: &mut Display, text: &str| {
            for c in text.chars() {
                display.text.push_back((source, c, TextStyle::Normal));
                source += 1;
            }
            display.update_callsigns();
        };
        let names = |display: &Display| {
            display.recent_callsigns.iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>().join(" ")
        };

        append(&mut display, "VU2REC IZ1AAA IZ1BBB IZ1CCC ");
        assert_eq!(names(&display), "IZ1AAA IZ1BBB IZ1CCC");
        append(&mut display, "VU2REC ");
        assert_eq!(names(&display), "IZ1BBB IZ1CCC VU2REC");
        assert!(display.callsign_marks[display.text.len() - 7..display.text.len() - 1]
            .iter().all(|marked| *marked));
        display.update_callsigns();
        assert_eq!(names(&display), "IZ1BBB IZ1CCC VU2REC");
        append(&mut display, "IZ1BBB ");
        assert_eq!(names(&display), "IZ1CCC VU2REC IZ1BBB");
    }

    #[test]
    fn own_callsign_is_excluded_from_list_and_highlighting() {
        let mut display = Display::new(true, 600.0);
        display.enable_callsigns();
        display.set_mycallsign(Some("iz1aaa".into()));
        display.callsigns = Some(Database::parse("Italy:15:28:EU:42:-12:-1:I:IZ;").unwrap());
        let received = "IZ1BBB IZ1AAA IZ1AAAB IZ1AAA/P EA8/IZ1AAA ";
        display.text.extend(received.chars().enumerate()
            .map(|(i, c)| (i as u64, c, TextStyle::Normal)));
        display.text.extend("IZ1AAA ".chars().map(|c| (u64::MAX, c, TextStyle::Transmitted)));
        display.update_callsigns();
        let names: Vec<_> = display.recent_callsigns.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["IZ1BBB", "IZ1AAAB"]);
        let own_start = received.find("IZ1AAA ").unwrap();
        assert!(display.callsign_marks[own_start..own_start + 6].iter().all(|marked| !marked));
        assert!(display.callsign_marks[received.find("IZ1AAAB").unwrap()]);
        let text: String = display.text.iter().map(|(_, c, _)| c).collect();
        assert_eq!(text, format!("{received}IZ1AAA "));

        assert!(display.replace_text(0, 6, "IZ1AAA"));
        display.update_callsigns();
        let names: Vec<_> = display.recent_callsigns.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["IZ1AAAB"]);
    }

    #[test]
    fn transmitted_callsigns_do_not_enter_the_received_list() {
        let mut display = Display::new(false, 600.0);
        display.enable_callsigns();
        display.callsigns = Some(Database::parse("Italy:15:28:EU:42:-12:-1:I:IZ,I;").unwrap());
        for character in "IZ1AAA I1UBOW ".chars() {
            display.push_transmitted(character);
            display.update_callsigns();
        }
        assert!(display.recent_callsigns.is_empty());

        display.text.extend(
            "IZ1BBB "
                .chars()
                .enumerate()
                .map(|(i, c)| (i as u64, c, TextStyle::Normal)),
        );
        display.update_callsigns();
        let names: Vec<_> = display.recent_callsigns.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["IZ1BBB"]);
        let text: String = display.text.iter().map(|(_, c, _)| c).collect();
        assert_eq!(text, "IZ1AAA I1UBOW IZ1BBB ");
    }

    #[test]
    fn correction_preserves_its_position_among_other_callsigns() {
        let mut display = Display::new(true, 600.0);
        display.enable_callsigns();
        display.callsigns = Some(Database::parse("Italy:15:28:EU:42:-12:-1:I:IZ;").unwrap());
        let text = "IZ1AAA IZ1BBB IZ1CCC ";
        display.text.extend(text.chars().enumerate().map(|(i, c)| (i as u64, c, TextStyle::Normal)));
        display.update_callsigns();
        let start = text.find("IZ1BBB").unwrap() as u64;
        assert!(display.mark_pending(start, start + 6));
        display.update_callsigns();
        assert!(display.replace_text(start, start + 6, "IZ1DDD"));
        display.update_callsigns();
        let names: Vec<_> = display.recent_callsigns.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["IZ1AAA", "IZ1DDD", "IZ1CCC"]);
        display.update_callsigns();
        let names: Vec<_> = display.recent_callsigns.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["IZ1AAA", "IZ1DDD", "IZ1CCC"]);
    }

    #[test]
    fn reserves_callsign_rows_even_when_empty_and_preserves_a_text_row() {
        let mut display = Display::new(false, 600.0);
        display.enable_callsigns();
        display.callsign_info = vec!["CTY updated: not downloaded".into(), "CTY file: /tmp/cty.dat".into()];
        let mut bytes = Vec::new();
        display.render(&mut bytes, 80, 8).unwrap();
        let rendered = String::from_utf8(bytes).unwrap();
        assert!(rendered.contains("\x1b[2;1H"));
        assert!(rendered.contains("\x1b[3;1H\x1b[3;2mCTY updated: not downloaded"));
        assert!(rendered.contains("\x1b[4;1H\x1b[3;2mCTY file: /tmp/cty.dat"));
        assert!(rendered.contains("\x1b[5;1H\x1b[6;1H\x1b[0;36m─ RX / TX "));
        assert!(rendered.contains("\x1b[7;1H"));

        let mut bytes = Vec::new();
        display.render(&mut bytes, 80, 3).unwrap();
        let rendered = String::from_utf8(bytes).unwrap();
        assert!(rendered.contains("\x1b[3;1H"));
        assert!(!rendered.contains("\x1b[4;1H"));
    }

    #[test]
    fn callsign_details_fit_narrow_screen_without_overwriting_rx_or_tx() {
        let mut display = Display::new(false, 600.0);
        display.enable_callsigns();
        display.enable_input();
        display.callsigns = Some(Database::parse("Italy:15:28:EU:42:-12:-1:I:IZ;").unwrap());
        display.text.extend(
            "IZ1ABC "
                .chars()
                .enumerate()
                .map(|(i, c)| (i as u64, c, TextStyle::Normal)),
        );
        display.update_callsigns();
        let mut bytes = Vec::new();
        display.render(&mut bytes, 16, 7).unwrap();
        let rendered = String::from_utf8(bytes).unwrap();
        assert!(rendered.contains("\x1b[4;1H\x1b[1;92mIZ1ABC\x1b[0m\x1b[0m · Italy"));
        assert!(rendered.contains("\x1b[5;1H\x1b[0;36m─ RX / TX "));
        assert!(rendered.contains("\x1b[6;1H\x1b[1;92mIZ1ABC"));
        assert!(rendered.contains("\x1b[7;1H\x1b[1;95mTX❯ "));
    }

    #[test]
    fn separator_yields_to_text_and_input_in_short_terminals() {
        let mut display = Display::new(false, 600.0);
        display.enable_callsigns();
        display.enable_input();
        display.text.push_back((0, 'E', TextStyle::Normal));
        for (rows, separator) in [(4, false), (5, true)] {
            let mut bytes = Vec::new();
            display.render(&mut bytes, 20, rows).unwrap();
            let rendered = String::from_utf8(bytes).unwrap();
            assert_eq!(rendered.contains("─ RX / TX "), separator);
            assert!(rendered.contains(&format!("\x1b[{};1HE", rows - 1)));
            assert!(rendered.contains(&format!("\x1b[{rows};1H\x1b[1;95mTX❯ ")));
        }
    }

    #[test]
    fn receive_pause_preserves_correction_ranges_and_scrolls_by_lines() {
        let mut display = Display::new(true, 600.0);
        display.enable_input();
        display.text.extend(
            "ONE TWO"
                .chars()
                .enumerate()
                .map(|(i, c)| (i as u64, c, TextStyle::Pending)),
        );
        display.receive_pause().unwrap();
        display.receive_pause().unwrap();
        display.text.extend(
            " THREE"
                .chars()
                .enumerate()
                .map(|(i, c)| ((i + 7) as u64, c, TextStyle::Normal)),
        );
        assert!(display.replace_text(0, 7, "ONE"));
        let text: String = display.text.iter().map(|(_, c, _)| c).collect();
        assert_eq!(text, "ONE\n THREE");

        let mut output = Vec::new();
        display.render(&mut output, 80, 5).unwrap();
        let rendered = String::from_utf8(output).unwrap();
        assert!(rendered.contains("ONE\r\n THREE"), "{rendered:?}");

        display.text.push_back((u64::MAX, '\n', TextStyle::Normal));
        display.text.push_back((13, 'X', TextStyle::Normal));
        let mut output = Vec::new();
        display.render(&mut output, 80, 4).unwrap();
        let rendered = String::from_utf8(output).unwrap();
        assert!(!rendered.contains("ONE"));
        assert!(rendered.contains(" THREE\r\nX"), "{rendered:?}");
    }

    #[test]
    fn redraw_keeps_status_separate_and_wraps_continuous_text() {
        let mut display = Display::new(false, 600.0);
        display.text.extend(
            "ABCDEFGHIJK"
                .chars()
                .enumerate()
                .map(|(i, c)| (i as u64, c, TextStyle::Normal)),
        );
        display.wpm = 20;
        display.level = 0.125;
        let mut bytes = Vec::new();
        display.render(&mut bytes, 6, 3).unwrap();
        assert_eq!(
            String::from_utf8(bytes).unwrap(),
            "\x1b[H\x1b[2JFreq:\x1b[2;1HFGHIJ\r\nK"
        );
    }

    #[test]
    fn corrections_replace_only_their_original_range() {
        let mut display = Display::new(false, 600.0);
        display.text.extend(
            "HILLO WORLD"
                .chars()
                .enumerate()
                .map(|(i, c)| (i as u64, c, TextStyle::Normal)),
        );
        assert!(display.replace_text(0, 5, "HELLO!"));
        assert!(display.replace_text(6, 11, "CW"));
        assert_eq!(
            display.text.iter().map(|(_, c, _)| c).collect::<String>(),
            "HELLO! CW"
        );
    }

    #[test]
    fn highlights_only_changed_or_added_words_across_redraws() {
        let mut display = Display::new(true, 600.0);
        display.text.extend(
            "CQ 5NN DE IZ1ABC"
                .chars()
                .enumerate()
                .map(|(i, c)| (i as u64, c, TextStyle::Normal)),
        );
        assert!(display.replace_text(0, 16, "CQ 599 DE IZ1ABC TEST"));
        let mut bytes = Vec::new();
        display.render(&mut bytes, 80, 3).unwrap();
        assert!(String::from_utf8(bytes)
            .unwrap()
            .ends_with("CQ \x1b[0;96m599\x1b[0m DE IZ1ABC \x1b[0;96mTEST\x1b[0m"));
        let mut bytes = Vec::new();
        display.render(&mut bytes, 80, 3).unwrap();
        assert!(String::from_utf8(bytes)
            .unwrap()
            .contains("\x1b[0;96m599\x1b[0m"));
    }

    #[test]
    fn pending_ranges_become_normal_or_changed_when_their_reply_arrives() {
        let mut display = Display::new(true, 600.0);
        display.text.extend(
            "CQ 5NN DE TEST"
                .chars()
                .enumerate()
                .map(|(i, c)| (i as u64, c, TextStyle::Normal)),
        );
        assert!(display.mark_pending(0, 7));
        let mut bytes = Vec::new();
        display.render(&mut bytes, 80, 3).unwrap();
        assert!(String::from_utf8(bytes)
            .unwrap()
            .ends_with("\x1b[1;93mCQ 5NN \x1b[0mDE TEST"));

        assert!(display.mark_pending(7, 14));
        assert!(display.replace_text(0, 7, "CQ 599 "));
        let mut bytes = Vec::new();
        display.render(&mut bytes, 80, 3).unwrap();
        assert!(String::from_utf8(bytes)
            .unwrap()
            .ends_with("CQ \x1b[0;96m599\x1b[0m \x1b[1;93mDE TEST\x1b[0m"));

        assert!(display.replace_text(7, 14, "DE TEST"));
        let mut bytes = Vec::new();
        display.render(&mut bytes, 80, 3).unwrap();
        assert!(String::from_utf8(bytes)
            .unwrap()
            .ends_with("CQ \x1b[0;96m599\x1b[0m DE TEST"));
    }

    #[test]
    fn overlapping_window_tail_stays_pending_until_revised() {
        let mut display = Display::new(true, 600.0);
        display.text.extend(
            "S9A TEST S9A TEST"
                .chars()
                .enumerate()
                .map(|(i, c)| (i as u64, c, TextStyle::Normal)),
        );
        assert!(display.mark_pending(0, 17));
        assert!(display.replace_text(0, 9, "S59A TEST "));
        let mut bytes = Vec::new();
        display.render(&mut bytes, 80, 3).unwrap();
        assert!(String::from_utf8(bytes)
            .unwrap()
            .ends_with("\x1b[0;96mS59A\x1b[0m TEST \x1b[1;93mS9A TEST\x1b[0m"));

        assert!(display.replace_text(9, 17, "S59A TEST"));
        let mut bytes = Vec::new();
        display.render(&mut bytes, 80, 3).unwrap();
        assert!(String::from_utf8(bytes)
            .unwrap()
            .ends_with("\x1b[0;96mS59A\x1b[0m TEST \x1b[0;96mS59A\x1b[0m TEST"));
    }

    #[test]
    fn a_reply_for_trimmed_history_clears_remaining_pending_style() {
        let mut display = Display::new(true, 600.0);
        display.text.extend(
            "BC".chars()
                .enumerate()
                .map(|(i, c)| (i as u64 + 1, c, TextStyle::Pending)),
        );
        assert!(display.replace_text(0, 3, "XYZ"));
        let mut bytes = Vec::new();
        display.render(&mut bytes, 80, 3).unwrap();
        assert!(String::from_utf8(bytes).unwrap().ends_with("\x1b[2;1HBC"));
    }

    #[test]
    fn unchanged_words_remain_uncolored_after_insertions_and_deletions() {
        let marked = mark_changed_words("CQ CQ DE OLD 5NN", "CQ NEW CQ DE 599");
        let changed: String = marked
            .iter()
            .filter(|(_, changed)| *changed)
            .map(|(c, _)| c)
            .collect();
        assert_eq!(changed, "NEW599");
        assert!(mark_changed_words("CQ  CQ", "CQ CQ")
            .iter()
            .all(|(_, changed)| !changed));
        assert!(mark_changed_words("CQ", "").is_empty());
    }

    #[test]
    fn highlighted_text_wraps_and_resets_terminal_color() {
        let mut display = Display::new(true, 600.0);
        display.text.extend(
            "OLD"
                .chars()
                .enumerate()
                .map(|(i, c)| (i as u64, c, TextStyle::Normal)),
        );
        assert!(display.replace_text(0, 3, "ABCDEFG"));
        let mut bytes = Vec::new();
        display.render(&mut bytes, 6, 3).unwrap();
        assert!(String::from_utf8(bytes)
            .unwrap()
            .ends_with("\x1b[0;96mABCDE\r\nFG\x1b[0m"));
        assert!(!display.replace_text(0, 0, "X"));
    }

    #[test]
    fn corrected_text_clears_bold_after_pending_text() {
        let mut display = Display::new(true, 600.0);
        display.text.push_back((0, 'A', TextStyle::Pending));
        display.text.push_back((1, 'B', TextStyle::Changed));
        let mut bytes = Vec::new();
        display.render(&mut bytes, 80, 3).unwrap();
        assert!(String::from_utf8(bytes)
            .unwrap()
            .ends_with("\x1b[1;93mA\x1b[0;96mB\x1b[0m"));
    }

    #[test]
    fn ai_indicator_is_green_only_during_requests() {
        let mut display = Display::new(true, 600.0);
        for (phase, color) in [
            (Phase::Waiting, "\x1b[90m"),
            (Phase::Working, "\x1b[1;92m"),
            (Phase::Ready, "\x1b[90m"),
        ] {
            display.update_ollama_status(Status { phase });
            for width in [6, 23, 40, 80, 120] {
                let mut bytes = Vec::new();
                display.render(&mut bytes, width, 3).unwrap();
                let text = String::from_utf8(bytes).unwrap();
                let status = text.split("\x1b[2;1H").next().unwrap();
                assert!(status.contains(&format!(" AI \x1b[0m{color}●")));
                assert!(!status.contains('\u{1f4a1}'));
            }
        }
    }

    #[test]
    fn ai_error_remains_visible_with_long_radio_status() {
        let mut display = Display::new(true, 600.0);
        display.set_mycallsign(Some("IU1BOW".into()));
        display.set_radio_frequency(Some(28049100));
        display.update_ollama_status(Status { phase: Phase::Error });
        for width in [23, 50, 60, 74, 75, 100] {
            let mut bytes = Vec::new();
            display.render(&mut bytes, width, 3).unwrap();
            let text = String::from_utf8(bytes).unwrap();
            let status = text.split("\x1b[2;1H").next().unwrap();
            assert!(status.contains(" AI \x1b[0m\x1b[1;91m●"));
        }
    }

    #[test]
    fn radio_status_distinguishes_rf_from_audio_tone() {
        let mut display = Display::new(false, 600.0);
        display.set_radio_frequency(Some(28049100));
        for width in [50, 100] {
            let mut output = Vec::new();
            display.render(&mut output, width, 3).unwrap();
            let text = String::from_utf8(output).unwrap();
            assert!(text.contains("28.049.10"));
            assert!(text.contains("Tone"));
            assert!(text.contains("600 Hz"));
        }
        display.set_radio_frequency(None);
        let mut output = Vec::new();
        display.render(&mut output, 50, 3).unwrap();
        assert!(String::from_utf8(output).unwrap().contains("RF: ?"));
    }

    #[test]
    fn radio_frequency_groups_hertz_and_omits_last_digit() {
        assert_eq!(format_radio_frequency(28_049_100), "28.049.10");
        assert_eq!(format_radio_frequency(14_074_129), "14.074.12");
        assert_eq!(format_radio_frequency(1_000), "1.00");
        assert_eq!(format_radio_frequency(999), "99");
        assert_eq!(format_radio_frequency(9), "0");
    }

    #[test]
    fn radio_strength_shows_s_units_and_follows_frequency() {
        assert_eq!(format_radio_strength(RadioStrength::Measured(-60)), "<S1  ");
        assert_eq!(format_radio_strength(RadioStrength::Measured(-12)), "S7   ");
        assert_eq!(format_radio_strength(RadioStrength::Measured(0)), "S9   ");
        assert_eq!(format_radio_strength(RadioStrength::Measured(20)), "S9+20");
        assert_eq!(format_radio_strength(RadioStrength::Measured(99)), "S9+99");
        assert_eq!(format_radio_strength(RadioStrength::Measured(100)), "+100 ");
        assert_eq!(format_radio_strength(RadioStrength::Measured(999)), "+999 ");
        assert_eq!(format_radio_strength(RadioStrength::Measured(1000)), ">+999");
        assert_eq!(format_radio_strength(RadioStrength::Unsupported), "S--  ");
        let mut display = Display::new(false, 600.0);
        display.set_radio_frequency(Some(28_049_100));
        display.set_radio_strength(RadioStrength::Measured(-12));
        for width in [50, 100] {
            let mut output = Vec::new();
            display.render(&mut output, width, 3).unwrap();
            let output = String::from_utf8(output).unwrap();
            assert!(output.find("28.049.10").unwrap() < output.find("S7").unwrap());
            assert!(output.find("S7").unwrap() < output.find("Tone").unwrap());
        }
    }

    #[test]
    fn radio_meter_shows_instantaneous_strength_and_unknown_readings() {
        assert_eq!(radio_meter(RadioStrength::Measured(-60)), "░░░░░░░░░░");
        assert_eq!(radio_meter(RadioStrength::Measured(0)), "█████░░░░░");
        assert_eq!(radio_meter(RadioStrength::Measured(60)), "██████████");
        assert_eq!(radio_meter(RadioStrength::Measured(i32::MAX)), "██████████");
        assert_eq!(radio_meter(RadioStrength::Unavailable), "──────────");
        assert_eq!(radio_meter(RadioStrength::Unsupported), "──────────");

        let mut display = Display::new(true, 600.0);
        display.set_mycallsign(Some("IU1BOW".into()));
        display.set_radio_frequency(Some(28_049_100));
        display.set_radio_strength(RadioStrength::Measured(0));
        for width in [80, 120] {
            for transmitting in [false, true] {
                display.transmitting = transmitting;
                let mut output = Vec::new();
                display.render(&mut output, width, 8).unwrap();
                let output = String::from_utf8(output).unwrap();
                let status = output.split("\x1b[2;1H").next().unwrap();
                assert!(status.contains("S. "));
                assert!(status.contains("█████░░░░░"));
                assert!(status.contains("WPM"));
                assert!(status.contains(" AI "));
            }
        }
        display.set_radio_strength(RadioStrength::Unavailable);
        let mut output = Vec::new();
        display.render(&mut output, 120, 8).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("S?"));
        assert!(output.contains("──────────"));
    }

    #[test]
    fn radio_strength_changes_do_not_move_status_fields() {
        let mut display = Display::new(false, 600.0);
        display.set_radio_frequency(Some(28_049_100));
        for width in [60, 100] {
            let mut positions = None;
            for strength in [
                RadioStrength::Measured(-60),
                RadioStrength::Measured(-24),
                RadioStrength::Measured(20),
                RadioStrength::Measured(100),
                RadioStrength::Measured(1000),
                RadioStrength::Unsupported,
                RadioStrength::Unavailable,
            ] {
                display.set_radio_strength(strength);
                let mut output = Vec::new();
                display.render(&mut output, width, 3).unwrap();
                let output = String::from_utf8(output).unwrap();
                let current = [output.find("Tone").unwrap(), output.find("NR").unwrap(), output.find("WPM").unwrap()];
                if let Some(expected) = positions {
                    assert_eq!(current, expected);
                } else {
                    positions = Some(current);
                }
            }
        }
    }

    #[test]
    fn status_fields_have_no_pipe_separators() {
        let mut display = Display::new(true, 600.0);
        display.set_mycallsign(Some("IU1BOW".into()));
        display.set_radio_frequency(Some(28_049_100));
        display.set_radio_strength(RadioStrength::Measured(-12));
        display.transmitting = true;
        display.update_level(1.0, 1.0, Instant::now());

        for rows in [3, 8] {
            let mut output = Vec::new();
            display.render(&mut output, 120, rows).unwrap();
            let output = String::from_utf8(output).unwrap();
            let status = output.split("\x1b[2;1H").next().unwrap();
            assert!(!status.contains('│'));
            for label in ["IU1BOW", "RF ", "28.049.10", "S. ", "S7", "Tone", "NR", "WPM", "AI", "TX"] {
                assert!(status.contains(label), "missing {label}");
            }
            if rows == 3 {
                assert!(status.contains("\x1b[1;95;48;5;237m┃"));
            }
        }
    }

    #[test]
    fn indicator_lights_follow_rx_tx_and_ollama_states() {
        let mut display = Display::new(true, 600.0);
        display.set_radio_frequency(Some(28_049_100));
        display.receiving_tone = true;
        display.update_ollama_status(Status { phase: Phase::Working });
        let mut output = Vec::new();
        display.render(&mut output, 120, 8).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("\x1b[0;36mRF "));
        assert!(!output.contains("● \x1b[0m\x1b[0;36mRF "));
        assert!(output.contains("AUDIO \x1b[0m\x1b[1;92m● "));
        assert!(output.contains(" AI \x1b[0m\x1b[1;92m●"));

        display.set_radio_frequency(None);
        display.receiving_tone = false;
        display.update_ollama_status(Status { phase: Phase::Error });
        let mut output = Vec::new();
        display.render(&mut output, 120, 8).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(!output.contains("● \x1b[0m\x1b[0;36mRF "));
        assert!(output.contains("AUDIO \x1b[0m\x1b[90m● "));
        assert!(output.contains(" AI \x1b[0m\x1b[1;91m●"));
        assert!(!output.contains('\u{1f4a1}'));

        display.transmitting = true;
        display.receiving_tone = true;
        let mut output = Vec::new();
        display.render(&mut output, 120, 8).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("AUDIO \x1b[0m\x1b[1;91m● "));
    }

    #[test]
    fn status_shows_filter_state_and_clips_unicode_safely() {
        let mut display = Display::new(true, 600.0);
        display.noise_filter = true;
        display.ollama = Some(Status {
            phase: Phase::Working,
        });
        let mut bytes = Vec::new();
        display.render(&mut bytes, 80, 3).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.contains("NR \x1b[0m\x1b[1;92mON\x1b[0m"));
        let mut bytes = Vec::new();
        display.render(&mut bytes, 27, 3).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.contains("NR: ON"));
        assert!(text.contains(" AI \x1b[0m\x1b[1;92m●"));
    }

    #[test]
    fn filter_toggle_keeps_wpm_and_meter_in_place() {
        fn status_line(display: &Display, columns: usize) -> String {
            let mut output = Vec::new();
            display.render(&mut output, columns, 3).unwrap();
            let output = String::from_utf8(output).unwrap();
            let status = output.split("\x1b[2;1H").next().unwrap();
            let mut characters = status.chars();
            let mut visible = String::new();
            while let Some(character) = characters.next() {
                if character == '\x1b' {
                    for character in characters.by_ref() {
                        if character.is_ascii_alphabetic() {
                            break;
                        }
                    }
                } else {
                    visible.push(character);
                }
            }
            visible
        }

        for columns in [55, 80] {
            let mut display = Display::new(false, 600.0);
            display.update_level(0.01, 0.1, Instant::now());
            let off = status_line(&display, columns);
            display.noise_filter = true;
            let on = status_line(&display, columns);
            for label in ["WPM", "█"] {
                let column = |line: &str| {
                    line[..line.find(label).unwrap()]
                        .chars()
                        .map(|character| character.width().unwrap_or(0))
                        .sum::<usize>()
                };
                assert_eq!(column(&on), column(&off), "{label}, {columns} columns");
            }
        }
    }

    #[test]
    fn level_meter_holds_peak_and_expires_or_rises() {
        let mut display = Display::new(false, 600.0);
        let now = Instant::now();
        display.update_level(0.1, 0.5, now);
        assert_eq!(level_meter(display.level, display.peak), "███████████░░░│░");
        display.update_level(0.0, 0.0, now + Duration::from_secs(1));
        assert_eq!(level_meter(display.level, display.peak), "███░░░░░░░░░░░│░");
        display.update_level(0.1, 1.0, now + Duration::from_secs(1));
        assert_eq!(level_meter(display.level, display.peak), "███████████░░░░│");
        display.update_level(0.0, 0.0, now + Duration::from_secs(3));
        assert_eq!(level_meter(display.level, display.peak), "░░░░░░░░░░░░░░░░");
        display.update_level(0.0, 0.0, now + Duration::from_secs(4));
        assert_eq!(level_meter(display.level, display.peak), "░░░░░░░░░░░░░░░░");
    }

    #[test]
    fn signal_graph_joins_samples_without_spaces() {
        let now = Instant::now();
        let history = VecDeque::from([
            (now - Duration::from_millis(700), 0.1),
            (now - Duration::from_millis(600), 0.1),
            (now - Duration::from_millis(400), 0.1),
            (now, 0.1),
        ]);
        assert_eq!(signal_graph(&history, now, 8), "▆▆▆▆▆▆▆▆");
        assert!(signal_graph(&history, now + Duration::from_secs(2), 8).trim().is_empty());

        let rising = VecDeque::from([
            (now - Duration::from_millis(200), 0.0),
            (now, 1.0),
        ]);
        assert_eq!(signal_graph(&rising, now, 3), "▁▅█");
        assert_eq!(signal_graph(&rising, now + Duration::from_millis(100), 5), " ▁▅█ ");

        let mut display = Display::new(false, 600.0);
        let samples: Vec<_> = (0..70)
            .map(|index| (now + Duration::from_millis(index * 100), index as f64))
            .collect();
        display.update_signal_history(&samples);
        assert_eq!(display.signal_history.len(), SIGNAL_SAMPLES);
        assert_eq!(display.signal_history.front().unwrap().1, 6.0);
    }

    #[test]
    fn own_callsign_and_graph_fit_status_without_hiding_peak() {
        let mut display = Display::new(false, 600.0);
        display.set_mycallsign(Some("IZ1ABC".into()));
        display.set_radio_frequency(Some(28_049_100));
        display.update_level(1.0, 1.0, Instant::now());
        display.update_signal_history(&[(Instant::now(), 0.5)]);
        display.text.push_back((0, 'E', TextStyle::Normal));
        let mut output = Vec::new();
        display.render(&mut output, 100, 8).unwrap();
        let rendered = String::from_utf8(output).unwrap();
        assert!(rendered.contains("\x1b[1;96mIZ1ABC\x1b[0m"));
        assert!(!rendered.contains("MY "));
        assert!(rendered.contains("28.049.10"));
        assert!(rendered.contains("\x1b[1;95;48;5;237m┃"));
        assert!(rendered.contains("\x1b[2;1H\x1b[1;36mAUDIO "));
        assert!(!rendered.contains("now"));
        let (_, graph) = rendered.split_once("\x1b[2;1H").unwrap();
        assert!(graph.find("┃").unwrap() < graph.find("▇").unwrap());
        assert!(!graph.split("\x1b[3;1H").next().unwrap().contains('│'));
        assert!(rendered.ends_with("\x1b[3;1HE"));

        let mut output = Vec::new();
        display.render(&mut output, 60, 8).unwrap();
        let rendered = String::from_utf8(output).unwrap();
        let (status, rest) = rendered.split_once("\x1b[2;1H").unwrap();
        assert!(status.contains("IZ1ABC"));
        assert!(status.contains("WPM"));
        let graph = rest.split("\x1b[3;1H").next().unwrap();
        assert!(graph.contains("\x1b[1;95;48;5;237m┃"));

        let mut output = Vec::new();
        display.render(&mut output, 40, 4).unwrap();
        let rendered = String::from_utf8(output).unwrap();
        assert!(rendered.contains("IZ1ABC"));
        assert!(!rendered.contains("MY IZ1ABC"));
        assert!(rendered.contains("Freq") || rendered.contains("Tone"));
        assert!(rendered.contains("\x1b[2;1H"));
        assert!(!rendered.contains("SIGNAL "));
    }

    #[test]
    fn meter_uses_logarithmic_scale_and_falls_slowly() {
        assert_eq!(level_meter(0.001, 0.0), "░░░░░░░░░░░░░░░░");
        assert_eq!(level_meter(0.01, 0.0), "██████░░░░░░░░░░");
        assert_eq!(level_meter(0.1, 0.0), "███████████░░░░░");
        assert_eq!(level_meter(1.0, 0.0), "████████████████");

        let now = Instant::now();
        let mut display = Display::new(false, 600.0);
        display.update_level(1.0, 1.0, now);
        display.update_level(0.0, 0.0, now + Duration::from_secs(1));
        assert_eq!(level_meter(display.level, 0.0), "████████░░░░░░░░");
        display.update_level(0.5, 0.5, now + Duration::from_millis(1100));
        assert_eq!(display.level, 0.5);
        display.update_level(0.0, 0.0, now + Duration::from_secs(4));
        assert_eq!(display.level, 0.0);

        let mut frequent = Display::new(false, 600.0);
        frequent.update_level(1.0, 1.0, now);
        for i in 1..=10 {
            frequent.update_level(0.0, 0.0, now + Duration::from_millis(i * 100));
        }
        let mut infrequent = Display::new(false, 600.0);
        infrequent.update_level(1.0, 1.0, now);
        infrequent.update_level(0.0, 0.0, now + Duration::from_secs(1));
        assert!((frequent.level - infrequent.level).abs() < 1e-12);
    }

    #[test]
    fn meter_is_in_status_and_does_not_displace_text() {
        let mut display = Display::new(false, 600.0);
        display.update_level(0.01, 0.1, Instant::now());
        display.text.push_back((0, 'E', TextStyle::Normal));
        let mut bytes = Vec::new();
        display.render(&mut bytes, 80, 3).unwrap();
        let output = String::from_utf8(bytes).unwrap();
        assert!(output.contains("WPM \x1b[0m\x1b[1m0\x1b[0m"));
        assert!(output.contains("\x1b[1;32;48;5;237m█\x1b[0m"));
        assert!(output.contains("\x1b[1;95;48;5;237m┃\x1b[0m"));
        assert!(output.contains("\x1b[48;5;237m \x1b[0m"));
        assert!(!output.contains("Livello:"));
        assert!(output.ends_with("\x1b[2;1HE"));
        assert_eq!(level_meter(2.0, 2.0), "███████████████│");
    }

    #[test]
    fn peak_and_empty_meter_share_background_in_compact_and_wide_status() {
        let mut display = Display::new(false, 600.0);
        display.update_level(0.01, 0.1, Instant::now());
        display.text.push_back((0, 'E', TextStyle::Normal));
        for columns in [55, 80] {
            let mut bytes = Vec::new();
            display.render(&mut bytes, columns, 3).unwrap();
            let output = String::from_utf8(bytes).unwrap();
            assert!(output.contains("\x1b[1;95;48;5;237m┃\x1b[0m"));
            assert!(output.contains("\x1b[48;5;237m \x1b[0m"));
            assert!(output.ends_with("\x1b[2;1HE"));
        }
    }

    #[test]
    fn wide_status_has_colored_meter_and_fits_with_ai_indicator() {
        let mut display = Display::new(true, 600.0);
        display.update_level(1.0, 1.0, Instant::now());
        display.update_ollama_status(Status { phase: Phase::Working });
        let mut bytes = Vec::new();
        display.render(&mut bytes, 60, 3).unwrap();
        let output = String::from_utf8(bytes).unwrap();
        assert!(output.contains(" AI \x1b[0m\x1b[1;92m●"));
        assert!(output.contains("\x1b[1;32;48;5;237m█\x1b[0m"));
        assert!(output.contains("\x1b[1;33;48;5;237m█\x1b[0m"));
        assert!(output.contains("\x1b[1;31;48;5;237m█\x1b[0m"));

        let status = output
            .split("\x1b[2;1H")
            .next()
            .unwrap()
            .strip_prefix("\x1b[H\x1b[2J")
            .unwrap();
        let mut visible = 0;
        let mut escape = false;
        for character in status.chars() {
            if character == '\x1b' {
                escape = true;
            } else if escape && character == 'm' {
                escape = false;
            } else if !escape {
                visible += character.width().unwrap_or(0);
            }
        }
        assert!(visible <= 59);
    }
}
