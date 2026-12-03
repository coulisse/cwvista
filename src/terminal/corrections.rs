use super::*;

impl Display {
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

    pub(super) fn mark_pending(&mut self, start: u64, end: u64) -> bool {
        let mut changed = false;
        for (source, _, style) in &mut self.text {
            if (start..end).contains(source) && *style != TextStyle::Pending {
                *style = TextStyle::Pending;
                changed = true;
            }
        }
        changed
    }

    pub(super) fn replace_text(&mut self, start: u64, end: u64, replacement: &str) -> bool {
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
}
