//! Keyboard thread: tuning keys, TX input line, macros and Esc.

use crate::output::DisplayHandle;
use crate::{transmit, tuning};
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::Arc;

/// Shared state the keyboard thread reads and updates.
pub struct Context {
    pub frequency: Arc<AtomicU64>,
    pub noise_filter: Arc<AtomicBool>,
    pub done: Arc<AtomicBool>,
    pub stop: Arc<AtomicBool>,
    pub display: Option<DisplayHandle>,
    /// True while a transmission is queued or running.
    pub busy: Arc<AtomicBool>,
    /// Raised by Esc to interrupt the running transmission.
    pub abort: Arc<AtomicBool>,
    pub transmit_tx: SyncSender<String>,
    pub max_frequency: f64,
    pub macros: [Option<String>; 12],
}

/// Read keys until `done` or `stop`; restores the terminal on exit.
pub fn run(mut keyboard: tuning::Keyboard, context: Context) -> io::Result<()> {
    let Context {
        frequency,
        noise_filter,
        done,
        stop,
        display,
        busy,
        abort,
        transmit_tx,
        max_frequency,
        macros,
    } = context;
    let result = (|| {
        let mut input = String::new();
        let mut cursor = 0usize;
        let mut history = tuning::TransmissionHistory::default();
        if let Some(display) = &display {
            display
                .lock()
                .map_err(|_| io::Error::other("blocco output danneggiato"))?
                .input(&input, cursor, None)?;
        }
        while !done.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed) {
            for key in keyboard.read_keys()? {
                match key {
                    tuning::Key::Tune(delta) => {
                        let current = f64::from_bits(frequency.load(Ordering::Relaxed));
                        let next = tuning::adjust_frequency(current, delta, max_frequency);
                        if next != current {
                            frequency.store(next.to_bits(), Ordering::Relaxed);
                            if let Some(display) = &display {
                                display
                                    .lock()
                                    .map_err(|_| {
                                        io::Error::other("blocco output danneggiato")
                                    })?
                                    .frequency(next)?;
                            } else {
                                writeln!(io::stderr().lock(), "\nFrequenza: {next} Hz")?;
                            }
                        }
                    }
                    tuning::Key::ToggleNoise => {
                        let enabled = !noise_filter.load(Ordering::Relaxed);
                        noise_filter.store(enabled, Ordering::Relaxed);
                        if let Some(display) = &display {
                            display
                                .lock()
                                .map_err(|_| io::Error::other("blocco output danneggiato"))?
                                .noise_filter(enabled)?;
                        } else {
                            writeln!(
                                io::stderr().lock(),
                                "\nFiltro anti-fruscio: {}",
                                if enabled { "ON" } else { "OFF" }
                            )?;
                        }
                    }
                    tuning::Key::PreviousTransmission | tuning::Key::NextTransmission => {
                        let previous_input = input.clone();
                        match key {
                            tuning::Key::PreviousTransmission => history.previous(&mut input),
                            tuning::Key::NextTransmission => history.next(&mut input),
                            _ => unreachable!(),
                        }
                        if input != previous_input {
                            cursor = input.len();
                        }
                        if let Some(display) = &display {
                            display
                                .lock()
                                .map_err(|_| io::Error::other("blocco output danneggiato"))?
                                .input(&input, cursor, None)?;
                        }
                    }
                    tuning::Key::CursorLeft | tuning::Key::CursorRight => {
                        cursor = match key {
                            tuning::Key::CursorLeft => cursor.saturating_sub(1),
                            tuning::Key::CursorRight => (cursor + 1).min(input.len()),
                            _ => unreachable!(),
                        };
                        if let Some(display) = &display {
                            display
                                .lock()
                                .map_err(|_| io::Error::other("blocco output danneggiato"))?
                                .input(&input, cursor, None)?;
                        }
                    }
                    tuning::Key::Character(character) => {
                        let error = if input.len() < 512 {
                            input.insert(cursor, character);
                            cursor += 1;
                            None
                        } else {
                            Some("Massimo 512 caratteri".into())
                        };
                        if let Some(display) = &display {
                            display
                                .lock()
                                .map_err(|_| io::Error::other("blocco output danneggiato"))?
                                .input(&input, cursor, error)?;
                        }
                    }
                    tuning::Key::Escape => {
                        // Stop a transmission in progress; otherwise Esc does nothing.
                        if busy.load(Ordering::SeqCst) {
                            abort.store(true, Ordering::SeqCst);
                        }
                    }
                    tuning::Key::Macro(number) => {
                        let error = match &macros[usize::from(number) - 1] {
                            None => Some(format!("Macro F{number} non definita")),
                            Some(text) if input.len() + text.len() > 512 => {
                                Some("Massimo 512 caratteri".into())
                            }
                            Some(text) => {
                                input.insert_str(cursor, text);
                                cursor += text.len();
                                None
                            }
                        };
                        if let Some(display) = &display {
                            display
                                .lock()
                                .map_err(|_| io::Error::other("blocco output danneggiato"))?
                                .input(&input, cursor, error)?;
                        }
                    }
                    tuning::Key::InvalidInput => {
                        if let Some(display) = &display {
                            display
                                .lock()
                                .map_err(|_| io::Error::other("blocco output danneggiato"))?
                                .input(
                                    &input,
                                    cursor,
                                    Some("Usare solo caratteri Morse ASCII".into()),
                                )?;
                        }
                    }
                    tuning::Key::Backspace => {
                        if cursor > 0 {
                            cursor -= 1;
                            input.remove(cursor);
                        }
                        if let Some(display) = &display {
                            display
                                .lock()
                                .map_err(|_| io::Error::other("blocco output danneggiato"))?
                                .input(&input, cursor, None)?;
                        }
                    }
                    tuning::Key::Enter => {
                        let submission = tuning::parse_submission(&input);
                        if let tuning::Submission::Command(command) = submission {
                            input.clear();
                            cursor = 0;
                            if let Some(display) = &display {
                                let mut display = display
                                    .lock()
                                    .map_err(|_| io::Error::other("blocco output danneggiato"))?;
                                display.screen_command(command);
                                display.input(&input, cursor, None)?;
                            }
                            continue;
                        }
                        let text = match submission {
                            tuning::Submission::Transmit(text) => text,
                            tuning::Submission::UnknownCommand => {
                                if let Some(display) = &display {
                                    display
                                        .lock()
                                        .map_err(|_| io::Error::other("blocco output danneggiato"))?
                                        .input(&input, cursor, Some("Comando sconosciuto: /HELP".into()))?;
                                }
                                continue;
                            }
                            tuning::Submission::Command(_) => unreachable!(),
                        };
                        let error = match transmit::normalize(text) {
                            Err(error) => Some(error),
                            Ok(text) => {
                                if busy
                                    .compare_exchange(
                                        false,
                                        true,
                                        Ordering::SeqCst,
                                        Ordering::SeqCst,
                                    )
                                    .is_err()
                                {
                                    Some("Trasmissione gia in corso".into())
                                } else {
                                    abort.store(false, Ordering::SeqCst);
                                    if transmit_tx.send(text.clone()).is_err() {
                                        return Err(io::Error::other(
                                            "thread decoder terminato",
                                        ));
                                    }
                                    if input.trim().starts_with("//") {
                                        history.record(input.trim().to_owned());
                                    } else {
                                        history.record(text);
                                    }
                                    input.clear();
                                    cursor = 0;
                                    None
                                }
                            }
                        };
                        if let Some(display) = &display {
                            display
                                .lock()
                                .map_err(|_| io::Error::other("blocco output danneggiato"))?
                                .input(&input, cursor, error)?;
                        }
                    }
                }
            }
        }
        Ok(())
    })();
    let restore = keyboard.restore();
    if result.is_err() || restore.is_err() {
        stop.store(true, Ordering::Relaxed);
    }
    result.and(restore)
}
