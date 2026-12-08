use serde_json::{json, Value};
use std::fs::File;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Waiting,
    Working,
    Ready,
    Incomplete,
    Invalid,
    Error,
}

#[derive(Clone, Copy)]
pub struct Status {
    pub phase: Phase,
}

impl Status {
    pub fn new() -> Self {
        Self {
            phase: Phase::Waiting,
        }
    }
}

pub struct Job {
    pub start: u64,
    pub end: u64,
    pub text: String,
    pub context_chars: usize,
    pub commit_chars: usize,
    /// Queue overloaded: return the text unchanged without asking the model.
    pub bypass: bool,
}

pub struct Reply {
    pub start: u64,
    pub end: u64,
    pub text: String,
    pub warning: Option<ResponseWarning>,
}

pub enum ResponseWarning {
    Incomplete,
    Invalid,
    Error(String),
}

impl Job {
    /// True when the new text holds only static-like letters (the short Morse ones: E I S H T A N M D), `?`
    /// and spaces: the model would just invent words, so it is not asked.
    pub fn is_noise_only(&self) -> bool {
        self.text.chars().skip(self.context_chars).all(|c| {
            c.is_whitespace()
                || matches!(
                    c.to_ascii_uppercase(),
                    'E' | 'I' | 'S' | 'H' | 'T' | 'A' | 'N' | 'M' | 'D' | '?'
                )
        })
    }

    fn original_reply(&self, warning: Option<ResponseWarning>) -> Reply {
        Reply {
            start: self.start,
            end: self.end,
            text: self
                .text
                .chars()
                .skip(self.context_chars)
                .take(self.commit_chars)
                .collect(),
            warning,
        }
    }
}

pub struct Corrector {
    agent: ureq::Agent,
    url: String,
    model: String,
    prompt: String,
    debug_log: Option<File>,
    /// The model reports the `thinking` capability: it must be told not to think
    /// (set by `verify_model`).
    thinking: bool,
    /// The NR switch (Ctrl+N): while on, static is removed before asking the model.
    pub noise_filter: Arc<AtomicBool>,
}

impl Corrector {
    pub fn new(port: u16, model: String, prompt: String, debug_log: Option<File>) -> Self {
        Self {
            agent: ureq::AgentBuilder::new()
                .try_proxy_from_env(false)
                .redirects(0)
                .timeout_connect(Duration::from_secs(3))
                .timeout_read(Duration::from_secs(90))
                .timeout_write(Duration::from_secs(3))
                .build(),
            url: format!("http://127.0.0.1:{port}"),
            model,
            prompt,
            debug_log,
            thinking: false,
            noise_filter: Arc::default(),
        }
    }

    fn log(&mut self, heading: &str, content: &str) -> io::Result<()> {
        if let Some(log) = &mut self.debug_log {
            writeln!(log, "\n--- {heading} ---\n{content}")
                .and_then(|_| log.flush())
                .map_err(|error| io::Error::other(format!("writing Ollama log: {error}")))?;
        }
        Ok(())
    }

    pub fn verify_model(&mut self) -> io::Result<()> {
        self.verify_model_inner()
    }

    fn verify_model_inner(&mut self) -> io::Result<()> {
        let body = json!({ "model": self.model });
        let response = match self
            .agent
            .post(&format!("{}/api/show", self.url))
            .timeout(Duration::from_secs(5))
            .send_json(body)
        {
            Ok(response) => response,
            Err(ureq::Error::Status(status, response)) => {
                let body = response.into_string().map_err(|error| {
                    io::Error::other(format!("reading Ollama response: {error}"))
                })?;
                let detail = serde_json::from_str::<Value>(&body)
                    .ok()
                    .and_then(|value| value["error"].as_str().map(str::to_owned));
                if status == 404
                    && detail.as_deref().is_some_and(|message| {
                        message.contains("model") && message.contains("not found")
                    })
                {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        format!(
                            "Ollama model '{}' is not installed; install it with: ollama pull {}",
                            self.model, self.model
                        ),
                    ));
                }
                return Err(io::Error::other(format!(
                    "Ollama model '{}' check failed (HTTP {status}): {}",
                    self.model,
                    detail.as_deref().unwrap_or("invalid response")
                )));
            }
            Err(error) => {
                return Err(io::Error::other(format!(
                    "cannot verify the Ollama model '{}': {error}",
                    self.model
                )));
            }
        };
        let value: Value = response.into_json().map_err(|error| {
            io::Error::other(format!("invalid Ollama verification response: {error}"))
        })?;
        if !value["details"].is_object() {
            return Err(io::Error::other(
                "Ollama verification response without model details",
            ));
        }
        self.thinking = value["capabilities"]
            .as_array()
            .is_some_and(|list| list.iter().any(|item| item == "thinking"));
        Ok(())
    }

    pub fn correct(&mut self, job: Job) -> io::Result<Reply> {
        self.correct_inner(job)
    }

    fn correct_inner(&mut self, job: Job) -> io::Result<Reply> {
        if job.text.trim().is_empty() || job.bypass || job.is_noise_only() {
            return Ok(job.original_reply(None));
        }
        let input = if self.noise_filter.load(Ordering::Relaxed) {
            remove_noise(job.text.trim())
        } else {
            job.text.trim().to_owned()
        };
        let mut body = json!({
            "model": self.model,
            "system": self.prompt,
            "prompt": input,
            "stream": false,
            "keep_alive": "10m",
            "options": {
                "temperature": 0, "top_p": 0.1, "repeat_penalty": 1.2,
                "num_ctx": 2048, "num_predict": 64
            }
        });
        // Thinking would use up the short answer budget: switch it off where it exists.
        // Models without the capability reject the option.
        if self.thinking {
            body["think"] = json!(false);
        }
        self.log("Input", &input)?;
        let response = match self
            .agent
            .post(&format!("{}/api/generate", self.url))
            .send_json(body)
        {
            Ok(response) => response,
            Err(error) => {
                let message = format!("Ollama: {error}");
                return Ok(job.original_reply(Some(ResponseWarning::Error(message))));
            }
        };
        let body = match response.into_string() {
            Ok(body) => body,
            Err(error) => {
                let message = format!("reading Ollama response: {error}");
                return Ok(job.original_reply(Some(ResponseWarning::Error(message))));
            }
        };
        let value: Value = match serde_json::from_str(&body) {
            Ok(value) => value,
            Err(_) => return Ok(job.original_reply(Some(ResponseWarning::Invalid))),
        };
        if let Some(output) = value["response"].as_str() {
            self.log("Output", output)?;
        }
        if value["done"].as_bool() != Some(true)
            || value["done_reason"]
                .as_str()
                .is_some_and(|reason| reason != "stop")
        {
            return Ok(job.original_reply(Some(ResponseWarning::Incomplete)));
        }
        let Some(corrected) = value["response"].as_str().map(str::trim) else {
            return Ok(job.original_reply(Some(ResponseWarning::Invalid)));
        };
        if repeated_output_loop(corrected)
            || corrected.is_empty()
            || corrected.chars().any(|character| {
                character.is_control()
                    || (!character.is_ascii() && !('\u{00c0}'..='\u{00ff}').contains(&character))
            })
            || corrected.len() > job.text.len().saturating_mul(2).max(32)
        {
            return Ok(job.original_reply(Some(ResponseWarning::Invalid)));
        }
        let leading = job.text.len() - job.text.trim_start().len();
        let trailing = job.text.len() - job.text.trim_end().len();
        let corrected = format!(
            "{}{}{}",
            " ".repeat(leading),
            corrected.to_uppercase(),
            " ".repeat(trailing)
        );
        let through_commit =
            corrected_prefix(&job.text, &corrected, job.context_chars + job.commit_chars)?;
        let context = if job.context_chars == 0 {
            String::new()
        } else {
            corrected_prefix(&job.text, &corrected, job.context_chars)?
        };
        let Some(text) = through_commit.strip_prefix(&context) else {
            return Ok(job.original_reply(Some(ResponseWarning::Invalid)));
        };
        Ok(Reply {
            start: job.start,
            end: job.end,
            text: text.to_owned(),
            warning: None,
        })
    }
}

/// Words made only of the letters that static produces.
const STATIC_LIKE_WORDS: [&str; 15] = [
    "ES", "IS", "HI", "HE", "IT", "TEST", "THE", "THIS", "HIS", "SEE", "SHE", "SET", "SIT", "SITE",
    "TIE",
];

fn is_static(token: &str) -> bool {
    let token = token.to_ascii_uppercase();
    token
        .chars()
        .all(|c| matches!(c, 'E' | 'I' | 'S' | 'H' | 'T'))
        && !STATIC_LIKE_WORDS.contains(&token.as_str())
}

/// Drop runs of static (two letters or more). A lone letter stays, and so does the
/// "E E" farewell after TU or 73. Text that is mostly static is returned unchanged:
/// there is no telling what in it is real.
fn remove_noise(text: &str) -> String {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    if tokens.iter().filter(|token| is_static(token)).count() * 2 > tokens.len() {
        return text.to_owned();
    }
    let mut kept: Vec<&str> = Vec::new();
    let mut rest = tokens.as_slice();
    while let Some(first) = rest.first() {
        let length = rest.iter().take_while(|token| is_static(token)).count();
        if length == 0 {
            kept.push(first);
            rest = &rest[1..];
            continue;
        }
        let (run, tail) = rest.split_at(length);
        let letters = run.concat();
        let farewell = letters.eq_ignore_ascii_case("EE")
            && kept
                .last()
                .is_some_and(|previous| previous.eq_ignore_ascii_case("TU") || *previous == "73");
        if letters.len() < 2 || farewell {
            kept.extend_from_slice(run);
        }
        rest = tail;
    }
    kept.join(" ")
}

fn repeated_output_loop(text: &str) -> bool {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    if tokens.len() >= 3 {
        let mut consecutive = 1;
        for pair in tokens.windows(2) {
            if pair[0].eq_ignore_ascii_case(pair[1]) {
                consecutive += 1;
                if consecutive >= 16 {
                    return true;
                }
            } else {
                consecutive = 1;
            }
        }
    }
    false
}

fn edit_distances(left: &[char], right: &[char]) -> Vec<Vec<usize>> {
    let mut distances = vec![vec![0; right.len() + 1]; left.len() + 1];
    for (i, row) in distances.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, value) in distances[0].iter_mut().enumerate() {
        *value = j;
    }
    for i in 1..=left.len() {
        for j in 1..=right.len() {
            distances[i][j] = (distances[i - 1][j] + 1)
                .min(distances[i][j - 1] + 1)
                .min(distances[i - 1][j - 1] + usize::from(left[i - 1] != right[j - 1]));
        }
    }
    distances
}

fn corrected_prefix(original: &str, corrected: &str, commit_chars: usize) -> io::Result<String> {
    let before: Vec<char> = original.chars().collect();
    let after: Vec<char> = corrected.chars().collect();
    if commit_chars == before.len() {
        return Ok(corrected.to_owned());
    }
    if commit_chars == 0 || commit_chars > before.len() {
        return Err(io::Error::other("invalid Ollama window limit"));
    }
    let prefix = edit_distances(&before[..commit_chars], &after);
    let before_tail: Vec<char> = before[commit_chars..].iter().rev().copied().collect();
    let after_reverse: Vec<char> = after.iter().rev().copied().collect();
    let suffix = edit_distances(&before_tail, &after_reverse);
    let ends_at_space = before[commit_chars - 1].is_whitespace();
    let candidates = (1..=after.len()).collect::<Vec<_>>();
    let aligned = candidates
        .iter()
        .copied()
        .filter(|&j| !ends_at_space || after[j - 1].is_whitespace())
        .collect::<Vec<_>>();
    let mut pool = if aligned.is_empty() {
        candidates
    } else {
        aligned
    };
    // Nothing at all: the committed part was only noise, now removed.
    pool.push(0);
    let boundary = pool
        .into_iter()
        .min_by_key(|&j| {
            (
                prefix[commit_chars][j] + suffix[before_tail.len()][after.len() - j],
                j.abs_diff(commit_chars),
            )
        })
        .ok_or_else(|| io::Error::other("cannot align the Ollama response with the window"))?;
    Ok(after[..boundary].iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noise_only_jobs_are_not_sent_to_the_model() {
        let job = |text: &str, context_chars| Job {
            start: 0,
            end: text.len() as u64,
            text: text.into(),
            context_chars,
            commit_chars: text.chars().count() - context_chars,
            bypass: false,
        };
        assert!(job("E I T ?S EE", 0).is_noise_only());
        assert!(job("DTT ET TETT T", 0).is_noise_only());
        assert!(!job("CQ DE IZ1ABC", 0).is_noise_only());
        assert!(job("CQ DE E E", 6).is_noise_only());
        assert!(!job("E E CQ", 0).is_noise_only());
        assert!(!job("TTTTT CQ", 0).is_noise_only());
        let mut corrector = Corrector::new(1, "m".into(), "p".into(), None);
        let reply = corrector.correct(job("E I T", 0)).unwrap();
        assert_eq!(reply.text, "E I T");
        assert!(reply.warning.is_none());
    }

    #[test]
    fn debug_log_write_failure_is_reported() {
        let log = std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/full")
            .unwrap();
        let mut corrector = Corrector::new(1, "test".into(), "test".into(), Some(log));
        let job = Job {
            start: 0,
            end: 2,
            text: "CQ".into(),
            context_chars: 0,
            commit_chars: 2,
            bypass: false,
        };
        assert!(corrector
            .correct(job)
            .err()
            .unwrap()
            .to_string()
            .contains("writing Ollama log"));
    }

    #[test]
    fn removes_static_but_keeps_words_and_farewell() {
        for (input, expected) in [
            ("EEEE CQ DE EA4ABC EA4ABC K I E", "CQ DE EA4ABC EA4ABC K"),
            ("CQ TEST DL1ABC DL1ABC EE", "CQ TEST DL1ABC DL1ABC"),
            ("IIII RST 579 EE TU", "RST 579 TU"),
            ("73 ES GL TU E E", "73 ES GL TU E E"),
            ("R FB 73 EE", "R FB 73 EE"),
            ("DE PA3GQR E K", "DE PA3GQR E K"),
            ("T N X F B", "T N X F B"),
            ("I H E ASEB EI E HE S T EE", "I H E ASEB EI E HE S T EE"),
        ] {
            assert_eq!(remove_noise(input), expected, "{input}");
        }
    }

    #[test]
    fn removed_noise_does_not_duplicate_text_across_the_commit_limit() {
        let original = "EEEE EEE CQ DE W1AW";
        assert_eq!(corrected_prefix(original, "CQ DE W1AW", 9).unwrap(), "");
        assert_eq!(corrected_prefix(original, "CQ DE W1AW", 12).unwrap(), "CQ ");
    }

    #[test]
    fn rejects_repeated_output_loops() {
        assert!(repeated_output_loop(
            "C599 C599 C599 C599 C599 C599 C599 C599 C599 C599 C599 C599 C599 C599 C599 C599"
        ));
        assert!(!repeated_output_loop("CQ CQ DE TEST"));
    }

    #[test]
    fn aligns_changed_lengths_and_repeated_words_at_window_boundary() {
        assert_eq!(
            corrected_prefix("S9A TEST S9A TEST", "S59A TEST S59A TEST", 9).unwrap(),
            "S59A TEST "
        );
        assert_eq!(
            corrected_prefix("CQ CQ DE TEST", "CQ CQ DE TEST", 6).unwrap(),
            "CQ CQ "
        );
        assert_eq!(corrected_prefix("CQ TEST", "CQTEST", 3).unwrap(), "CQ");
    }
}
