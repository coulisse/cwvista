//! Output pipeline: decoded events, AI correction worker and screen updates.

use crate::correction;
use crate::correction::{Corrector, Job, Phase, Reply, Status};
use crate::decoder::Decoded;
use crate::shutdown::Shutdown;
use crate::terminal;
use std::env;
use std::io::{self, Write};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

/// Jobs waiting for Ollama beyond which new text skips correction.
pub const MAX_PENDING_JOBS: usize = 8;

pub enum OutputEvent {
    Received(Decoded),
    Pause,
    Boundary(mpsc::Sender<()>),
    TransmitStart(String),
    Transmitted(char),
    TransmitEnd,
}

pub type DisplayHandle = Arc<Mutex<terminal::Display>>;

/// Queue an event for the output thread; fails if that thread is gone.
pub fn emit(events: &SyncSender<OutputEvent>, event: OutputEvent) -> io::Result<()> {
    events
        .send(event)
        .map_err(|_| io::Error::other("thread output terminato"))
}

/// Lock the shared screen; a poisoned lock means another thread panicked.
pub fn lock_display(display: &DisplayHandle) -> io::Result<MutexGuard<'_, terminal::Display>> {
    display
        .lock()
        .map_err(|_| io::Error::other("blocco output danneggiato"))
}

pub fn write_character(
    item: Decoded,
    display: &Option<DisplayHandle>,
    wpm: &AtomicU32,
) -> io::Result<()> {
    if let Some(display) = display {
        lock_display(display)?.character(item.character, item.wpm)?;
    } else {
        let stdout = io::stdout();
        let mut stdout = stdout.lock();
        write!(stdout, "{}", item.character)?;
        stdout.flush()?;
    }
    wpm.store(item.wpm, Ordering::Relaxed);
    Ok(())
}

pub fn apply_reply(reply: Reply, display: &Option<DisplayHandle>) -> io::Result<()> {
    if let Some(display) = display {
        let mut display = lock_display(display)?;
        if reply.warning.is_some() {
            display.uncorrected(reply.start, reply.end)
        } else {
            display.replace(reply.start, reply.end, &reply.text)
        }
    } else {
        let stdout = io::stdout();
        let mut stdout = stdout.lock();
        write!(stdout, "{}", reply.text)?;
        stdout.flush()
    }
}

pub fn transmit_event(event: OutputEvent, display: &Option<DisplayHandle>) -> io::Result<()> {
    let display = display
        .as_ref()
        .ok_or_else(|| io::Error::other("terminale TX non disponibile"))?;
    let mut display = lock_display(display)?;
    match event {
        OutputEvent::TransmitStart(message) => display.transmit_start(&message),
        OutputEvent::Transmitted(character) => display.transmitted(character),
        OutputEvent::TransmitEnd => display.transmit_end(),
        _ => unreachable!(),
    }
}

/// Text received but not yet sent to the model, with the overlap already used.
#[derive(Default)]
pub struct Windows {
    buffer: String,
    start: u64,
    previous: String,
}

impl Windows {
    /// Send one full window if enough text is waiting.
    fn next_window(
        &mut self,
        jobs: &mpsc::Sender<Job>,
        bypass: bool,
        display: &Option<DisplayHandle>,
    ) -> io::Result<bool> {
        submit(
            jobs,
            &mut self.buffer,
            &mut self.start,
            &mut self.previous,
            false,
            bypass,
            display,
        )
    }

    /// Send whatever is waiting, even a short block.
    fn flush(
        &mut self,
        jobs: &mpsc::Sender<Job>,
        bypass: bool,
        display: &Option<DisplayHandle>,
    ) -> io::Result<bool> {
        submit(
            jobs,
            &mut self.buffer,
            &mut self.start,
            &mut self.previous,
            true,
            bypass,
            display,
        )
    }
}

pub fn submit(
    jobs: &mpsc::Sender<Job>,
    text: &mut String,
    start: &mut u64,
    previous: &mut String,
    flush: bool,
    bypass: bool,
    display: &Option<DisplayHandle>,
) -> io::Result<bool> {
    let Some((window_chars, commit_chars)) = window_bounds(text, flush) else {
        return Ok(false);
    };
    let window: String = text.chars().take(window_chars).collect();
    let is_request = !window.trim().is_empty();
    let context: String = if flush && is_request {
        let chars: Vec<char> = previous.chars().collect();
        let mut start = chars
            .len()
            .saturating_sub(40usize.saturating_sub(window_chars));
        if start > 0 && !chars[start - 1].is_whitespace() {
            start = chars[start..]
                .iter()
                .position(|character| character.is_whitespace())
                .map_or(chars.len(), |offset| start + offset + 1);
        }
        chars[start..].iter().collect()
    } else {
        String::new()
    };
    let end = *start + commit_chars as u64;
    let window_end = *start + window_chars as u64;
    let job = Job {
        start: *start,
        end,
        text: format!("{context}{window}"),
        context_chars: context.chars().count(),
        commit_chars,
        bypass: bypass && is_request,
    };
    let is_request = is_request && !bypass;
    jobs.send(job)
        .map_err(|_| io::Error::other("thread Ollama terminato"))?;
    if is_request {
        if let Some(display) = display {
            lock_display(display)?.pending(*start, window_end)?;
        }
    }
    let byte_end = text
        .char_indices()
        .nth(commit_chars)
        .map_or(text.len(), |(index, _)| index);
    if flush {
        previous.clear();
    } else {
        *previous = window.chars().take(commit_chars).collect();
    }
    text.drain(..byte_end);
    *start = end;
    Ok(true)
}

pub fn window_bounds(text: &str, flush: bool) -> Option<(usize, usize)> {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return None;
    }
    if flush {
        return Some((chars.len(), chars.len()));
    }
    if chars.len() < 32 {
        return None;
    }
    let limit = chars.len().min(40);
    let window_end = (25..=limit)
        .rev()
        .find(|&end| {
            chars[end - 1].is_whitespace()
                && chars[..end]
                    .iter()
                    .collect::<String>()
                    .trim()
                    .chars()
                    .count()
                    >= 25
        })
        .or_else(|| (limit == 40).then_some(40))?;
    let midpoint = window_end / 2;
    let commit = (window_end / 4..=midpoint)
        .rev()
        .find(|&end| chars[end - 1].is_whitespace())
        .unwrap_or(midpoint);
    Some((window_end, commit))
}

pub fn report_ollama_status(
    status: Status,
    display: &Option<DisplayHandle>,
    log_status: bool,
    error_detail: Option<&str>,
) -> io::Result<()> {
    if let Some(display) = display {
        lock_display(display)?.ollama_status(status)
    } else if status.phase == Phase::Incomplete {
        writeln!(
            io::stderr().lock(),
            "cwvista: risposta Ollama incompleta; testo originale conservato"
        )
    } else if status.phase == Phase::Invalid {
        writeln!(
            io::stderr().lock(),
            "cwvista: correzione Ollama non valida; testo originale conservato"
        )
    } else if let Some(error) = error_detail {
        writeln!(
            io::stderr().lock(),
            "cwvista: {error}; testo originale conservato"
        )
    } else if log_status && status.phase == Phase::Working {
        writeln!(io::stderr().lock(), "AI: elaborazione")
    } else {
        Ok(())
    }
}

pub fn correcting_output(
    decoded: Receiver<OutputEvent>,
    display: Option<DisplayHandle>,
    wpm: Arc<AtomicU32>,
    mut corrector: Corrector,
    log_status: bool,
    stop: Shutdown,
) -> io::Result<()> {
    let (jobs, job_rx) = mpsc::channel::<Job>();
    let (reply_tx, replies) = mpsc::channel::<io::Result<Reply>>();
    let worker_display = display.clone();
    let worker = thread::spawn(move || {
        let mut status = Status::new();
        if let Err(error) = report_ollama_status(status, &worker_display, log_status, None) {
            let _ = reply_tx.send(Err(error));
            return;
        }
        for job in job_rx {
            let is_request = !job.text.trim().is_empty() && !job.is_noise_only() && !job.bypass;
            if job.bypass {
                // Overloaded: red dot, keep the original text, do not fail.
                status.phase = Phase::Error;
                if let Err(error) = report_ollama_status(
                    status,
                    &worker_display,
                    log_status,
                    Some("Ollama troppo lento: correzione saltata"),
                ) {
                    let _ = reply_tx.send(Err(error));
                    break;
                }
            }
            if is_request {
                status.phase = Phase::Working;
                if let Err(error) = report_ollama_status(status, &worker_display, log_status, None)
                {
                    let _ = reply_tx.send(Err(error));
                    break;
                }
            }
            let mut reply = corrector.correct(job);
            if is_request {
                let mut error_detail = None;
                match &reply {
                    Ok(reply) => {
                        status.phase = match reply.warning.as_ref() {
                            Some(correction::ResponseWarning::Incomplete) => Phase::Incomplete,
                            Some(correction::ResponseWarning::Invalid) => Phase::Invalid,
                            Some(correction::ResponseWarning::Error(error)) => {
                                error_detail = Some(error.as_str());
                                Phase::Error
                            }
                            None => Phase::Ready,
                        };
                    }
                    Err(_) => status.phase = Phase::Error,
                }
                if let Err(error) =
                    report_ollama_status(status, &worker_display, log_status, error_detail)
                {
                    reply = Err(error);
                }
            }
            let failed = reply.is_err();
            if reply_tx.send(reply).is_err() || failed {
                break;
            }
        }
    });
    let mut windows = Windows::default();
    let mut pending = 0usize;
    let mut last_character = Instant::now();
    loop {
        if stop.is_requested() {
            return Ok(());
        }
        while let Ok(reply) = replies.try_recv() {
            let reply = reply?;
            pending -= 1;
            apply_reply(reply, &display)?;
        }
        match decoded.recv_timeout(Duration::from_millis(100)) {
            Ok(OutputEvent::Received(item)) => {
                if display.is_some() {
                    write_character(
                        Decoded {
                            character: item.character,
                            wpm: item.wpm,
                        },
                        &display,
                        &wpm,
                    )?;
                } else {
                    wpm.store(item.wpm, Ordering::Relaxed);
                }
                windows.buffer.push(item.character);
                last_character = Instant::now();
                while windows.next_window(&jobs, pending >= MAX_PENDING_JOBS, &display)? {
                    pending += 1;
                }
            }
            Ok(OutputEvent::Boundary(ack)) => {
                // Transmission must not wait for the model: replies are applied
                // later by source position, so the screen order stays correct.
                pending +=
                    usize::from(windows.flush(&jobs, pending >= MAX_PENDING_JOBS, &display)?);
                windows.previous.clear();
                ack.send(())
                    .map_err(|_| io::Error::other("thread trasmissione terminato"))?;
            }
            Ok(OutputEvent::Pause) => {
                pending +=
                    usize::from(windows.flush(&jobs, pending >= MAX_PENDING_JOBS, &display)?);
                if let Some(display) = &display {
                    lock_display(display)?.receive_pause()?;
                }
            }
            Ok(event) => transmit_event(event, &display)?,
            Err(RecvTimeoutError::Timeout) => {
                if last_character.elapsed() >= Duration::from_secs(2) {
                    pending +=
                        usize::from(windows.flush(&jobs, pending >= MAX_PENDING_JOBS, &display)?);
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                pending +=
                    usize::from(windows.flush(&jobs, pending >= MAX_PENDING_JOBS, &display)?);
                break;
            }
        }
    }
    drop(jobs);
    while pending > 0 {
        if stop.is_requested() {
            return Ok(());
        }
        match replies.recv_timeout(Duration::from_millis(100)) {
            Ok(reply) => {
                apply_reply(reply?, &display)?;
                pending -= 1;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                return Err(io::Error::other("thread Ollama terminato"));
            }
        }
    }
    worker
        .join()
        .map_err(|_| io::Error::other("thread Ollama interrotto"))?;
    Ok(())
}

pub fn ollama_installed() -> bool {
    env::var_os("PATH").is_some_and(|path| {
        env::split_paths(&path)
            .any(|dir| std::fs::metadata(dir.join("ollama")).is_ok_and(|meta| meta.is_file()))
    })
}

/// Verifica il modello senza avviare nulla; l'errore spiega perche l'AI non e disponibile.
pub fn check_ollama(corrector: &mut Corrector) -> Result<(), String> {
    match corrector.verify_model() {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Err(error.to_string()),
        Err(error) if !ollama_installed() => Err(format!(
            "Ollama non risulta installato (comando 'ollama' assente dal PATH): {error}"
        )),
        Err(error) => Err(format!(
            "Ollama non e in esecuzione (avvialo con 'ollama serve'): {error}"
        )),
    }
}
