//! Keyboard thread: tuning keys, TX input line, macros and Esc.

use crate::config::{self, Config};
use crate::output::{lock_display, DisplayHandle};
use crate::settings::{Outcome, Settings};
use crate::shutdown::Shutdown;
use crate::{clipboard, transmit, tuning};
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::Arc;

/// Shared state the keyboard thread reads and updates.
pub struct Context {
    pub frequency: Arc<AtomicU64>,
    pub noise_filter: Arc<AtomicBool>,
    pub done: Shutdown,
    pub stop: Shutdown,
    pub display: Option<DisplayHandle>,
    /// True while a transmission is queued or running.
    pub busy: Arc<AtomicBool>,
    /// Raised by Esc to interrupt the running transmission.
    pub abort: Shutdown,
    pub transmit_tx: SyncSender<String>,
    pub max_frequency: f64,
    pub macros: [Option<String>; 12],
    /// The running configuration, edited by the settings screen.
    pub config: Config,
    /// Set by /QUIT: print a farewell once the screen is released.
    pub farewell: Arc<AtomicBool>,
    /// Shown in the TX bar when the program starts (for example why the AI is off).
    pub startup_notice: Option<String>,
}

const MAX_INPUT: usize = 512;

/// The keyboard thread's state: the TX bar text, its cursor and the history.
struct Keys {
    context: Context,
    display: Option<DisplayHandle>,
    input: String,
    cursor: usize,
    history: tuning::TransmissionHistory,
}

impl Keys {
    fn new(context: Context) -> Self {
        Self {
            display: context.display.clone(),
            context,
            input: String::new(),
            cursor: 0,
            history: tuning::TransmissionHistory::default(),
        }
    }

    /// Redraws the TX bar, if there is a screen.
    fn show(&self, error: Option<String>) -> io::Result<()> {
        if let Some(display) = &self.display {
            lock_display(display)?.input(&self.input, self.cursor, error)?;
        }
        Ok(())
    }

    fn set_input(&mut self, text: &str) {
        self.input = text.to_owned();
        self.cursor = self.input.len();
    }

    fn clear_input(&mut self) {
        self.input.clear();
        self.cursor = 0;
    }

    /// The command highlighted in the suggestion list, if one is shown.
    fn chosen_command(&self) -> io::Result<Option<&'static str>> {
        match &self.display {
            Some(display) => Ok(lock_display(display)?.suggestion_choice()),
            None => Ok(None),
        }
    }

    fn handle(&mut self, key: tuning::Key) -> io::Result<()> {
        if self.settings_screen_key(&key)? {
            return Ok(());
        }
        match key {
            tuning::Key::Tune(delta) => self.tune(delta),
            tuning::Key::ToggleNoise => self.toggle_noise(),
            tuning::Key::PreviousTransmission => self.browse(-1),
            tuning::Key::NextTransmission => self.browse(1),
            tuning::Key::Tab => {
                if let Some(command) = self.chosen_command()? {
                    self.set_input(command);
                    self.show(None)?;
                }
                Ok(())
            }
            tuning::Key::CursorLeft => self.move_cursor(self.cursor.saturating_sub(1)),
            tuning::Key::CursorRight => self.move_cursor((self.cursor + 1).min(self.input.len())),
            tuning::Key::Character(character) => self.insert(&character.to_string()),
            tuning::Key::Escape => self.escape(),
            tuning::Key::Macro(number) => self.macro_key(number),
            tuning::Key::InvalidInput => self.show(Some("Use only ASCII Morse characters".into())),
            tuning::Key::Backspace => {
                if self.cursor > 0 {
                    self.cursor -= 1;
                    self.input.remove(self.cursor);
                }
                self.show(None)
            }
            tuning::Key::Enter => self.enter(),
            tuning::Key::Click { column, row } => self.click(column, row),
            tuning::Key::Paste { primary } => self.paste(primary),
        }
    }

    /// While the settings screen is open it gets every key. True if it took this one.
    fn settings_screen_key(&mut self, key: &tuning::Key) -> io::Result<bool> {
        let Some(display) = self.display.clone() else {
            return Ok(false);
        };
        let mut screen = lock_display(&display)?;
        if !screen.settings_active() {
            return Ok(false);
        }
        let outcome = screen.settings_key(key.clone())?;
        drop(screen);
        let notice = match outcome {
            Outcome::Saved(saved) => Some(format!(
                "Settings saved ({}): restart to apply",
                saved
                    .path
                    .map(|path| path.display().to_string())
                    .unwrap_or_default()
            )),
            _ => None,
        };
        self.show(notice)?;
        Ok(true)
    }

    fn tune(&self, delta: i32) -> io::Result<()> {
        let context = &self.context;
        let current = f64::from_bits(context.frequency.load(Ordering::Relaxed));
        let next = tuning::adjust_frequency(current, delta, context.max_frequency);
        if next != current {
            context.frequency.store(next.to_bits(), Ordering::Relaxed);
            if let Some(display) = &self.display {
                lock_display(display)?.frequency(next)?;
            } else {
                writeln!(io::stderr().lock(), "\nFrequency: {next} Hz")?;
            }
        }
        Ok(())
    }

    fn toggle_noise(&self) -> io::Result<()> {
        let enabled = !self.context.noise_filter.load(Ordering::Relaxed);
        self.context.noise_filter.store(enabled, Ordering::Relaxed);
        if let Some(display) = &self.display {
            lock_display(display)?.noise_filter(enabled)?;
        } else {
            writeln!(
                io::stderr().lock(),
                "\nNoise filter: {}",
                if enabled { "ON" } else { "OFF" }
            )?;
        }
        Ok(())
    }

    /// Up (-1) and Down (+1): pick a command while suggestions are shown, otherwise
    /// browse the transmission history.
    fn browse(&mut self, delta: isize) -> io::Result<()> {
        if !tuning::suggestions(&self.input).is_empty() {
            if let Some(display) = &self.display {
                lock_display(display)?.suggestion_move(delta)?;
            }
            return Ok(());
        }
        let previous = self.input.clone();
        if delta < 0 {
            self.history.previous(&mut self.input);
        } else {
            self.history.next(&mut self.input);
        }
        if self.input != previous {
            self.cursor = self.input.len();
        }
        self.show(None)
    }

    fn move_cursor(&mut self, cursor: usize) -> io::Result<()> {
        self.cursor = cursor;
        self.show(None)
    }

    fn insert(&mut self, text: &str) -> io::Result<()> {
        let error = if self.input.len() + text.len() <= MAX_INPUT {
            self.input.insert_str(self.cursor, text);
            self.cursor += text.len();
            None
        } else {
            Some(format!("At most {MAX_INPUT} characters"))
        };
        self.show(error)
    }

    fn macro_key(&mut self, number: u8) -> io::Result<()> {
        match self.context.macros[usize::from(number) - 1].clone() {
            None => self.show(Some(format!("Macro F{number} is not defined"))),
            Some(text) => self.insert(&text),
        }
    }

    /// Copies the clicked word of the RX / TX text to the clipboard.
    fn click(&self, column: usize, row: usize) -> io::Result<()> {
        let Some(display) = &self.display else {
            return Ok(());
        };
        let Some(word) = lock_display(display)?.clicked_word(column, row) else {
            return Ok(());
        };
        // The screen is not locked while the external tool runs.
        match clipboard::copy(&word) {
            Ok(()) => Ok(()),
            Err(error) => self.show(Some(error.to_string())),
        }
    }

    /// Inserts the clipboard (or primary selection) at the cursor of the TX bar.
    fn paste(&mut self, primary: bool) -> io::Result<()> {
        match clipboard::paste(primary) {
            Ok(text) => {
                let text = typeable(&text);
                if text.is_empty() {
                    Ok(())
                } else {
                    self.insert(&text)
                }
            }
            Err(error) => self.show(Some(error.to_string())),
        }
    }

    /// Stops a transmission in progress; otherwise clears the TX bar.
    fn escape(&mut self) -> io::Result<()> {
        if self.context.busy.load(Ordering::SeqCst) {
            self.context.abort.request();
        } else if !self.input.is_empty() {
            self.clear_input();
            self.history.reset();
            self.show(None)?;
        }
        Ok(())
    }

    fn enter(&mut self) -> io::Result<()> {
        // Enter on a partly typed command runs the highlighted suggestion.
        if !tuning::suggestions(&self.input).is_empty()
            && !matches!(
                tuning::parse_submission(&self.input),
                tuning::Submission::Command(_)
            )
        {
            if let Some(command) = self.chosen_command()? {
                self.set_input(command);
            }
        }
        match tuning::parse_submission(&self.input) {
            tuning::Submission::Command(command) => self.run_command(command),
            tuning::Submission::UnknownCommand => {
                self.show(Some("Unknown command: type /help".into()))
            }
            tuning::Submission::Transmit(text) => {
                let text = text.to_owned();
                self.transmit(&text)
            }
        }
    }

    fn run_command(&mut self, command: tuning::ScreenCommand) -> io::Result<()> {
        if matches!(command, tuning::ScreenCommand::Quit) {
            self.context.farewell.store(true, Ordering::SeqCst);
            self.context.stop.request();
            return Ok(());
        }
        self.clear_input();
        let Some(display) = self.display.clone() else {
            return Ok(());
        };
        let mut display = lock_display(&display)?;
        if matches!(command, tuning::ScreenCommand::Settings) {
            let config = &self.context.config;
            match config.path.clone().or_else(config::default_path) {
                Some(path) => display.open_settings(Settings::new(config, path, false)),
                None => display.input(
                    &self.input,
                    self.cursor,
                    Some("No config path: set HOME or XDG_CONFIG_HOME".into()),
                ),
            }
        } else {
            display.screen_command(command);
            display.input(&self.input, self.cursor, None)
        }
    }

    /// Queues a message for transmission.
    fn transmit(&mut self, text: &str) -> io::Result<()> {
        let error = match transmit::normalize(text) {
            Err(error) => Some(error),
            Ok(text) => {
                let busy = &self.context.busy;
                if busy
                    .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                    .is_err()
                {
                    Some("Transmission already in progress".into())
                } else {
                    self.context.abort.clear();
                    if self.context.transmit_tx.send(text.clone()).is_err() {
                        return Err(io::Error::other("decoder thread terminated"));
                    }
                    // A `//` message is kept as typed so it can be edited and sent again.
                    if self.input.trim().starts_with("//") {
                        self.history.record(self.input.trim().to_owned());
                    } else {
                        self.history.record(text);
                    }
                    self.clear_input();
                    None
                }
            }
        };
        self.show(error)
    }
}

/// Pasted text as it could have been typed: one line of printable ASCII.
fn typeable(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|character| matches!(character, ' '..='~'))
        .collect()
}

/// Read keys until `done` or `stop`; restores the terminal on exit.
pub fn run(mut keyboard: tuning::Keyboard, context: Context) -> io::Result<()> {
    let done = context.done.clone();
    let stop = context.stop.clone();
    let notice = context.startup_notice.clone();
    let mut keys = Keys::new(context);
    let result = (|| {
        keys.show(notice)?;
        while !done.is_requested() && !stop.is_requested() {
            for key in keyboard.read_keys()? {
                keys.handle(key)?;
            }
        }
        Ok(())
    })();
    let restore = keyboard.restore();
    if result.is_err() || restore.is_err() {
        stop.request();
    }
    result.and(restore)
}
