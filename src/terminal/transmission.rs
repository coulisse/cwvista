use super::*;

impl Display {
    pub fn enable_input(&mut self) {
        self.input = Some(String::new());
    }

    pub fn input(&mut self, input: &str, cursor: usize, error: Option<String>) -> io::Result<()> {
        if !input.is_empty() {
            self.help_visible = false;
        }
        let suggestions = crate::tuning::suggestions(input);
        if suggestions != self.suggestions {
            self.suggestion_selected = 0;
        }
        self.suggestions = suggestions;
        self.input = Some(input.to_owned());
        self.input_cursor = cursor;
        self.input_error = error;
        self.draw()
    }

    /// Moves the highlighted command suggestion.
    pub fn suggestion_move(&mut self, delta: isize) -> io::Result<()> {
        let last = self.suggestions.len().saturating_sub(1);
        self.suggestion_selected = self
            .suggestion_selected
            .saturating_add_signed(delta)
            .min(last);
        self.draw()
    }

    /// The highlighted command suggestion, if any are shown.
    pub fn suggestion_choice(&self) -> Option<&'static str> {
        self.suggestions
            .get(self.suggestion_selected)
            .map(|(command, _)| *command)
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
            ScreenCommand::Redraw | ScreenCommand::Settings | ScreenCommand::Quit => {}
            ScreenCommand::Help => self.help_visible = true,
        }
    }

    /// Show the whole message at once; `transmitted` then highlights each character.
    pub fn transmit_start(&mut self, message: &str) -> io::Result<()> {
        self.transmitting = true;
        self.receiving_tone = false;
        self.tone_offset = None;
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

    pub(super) fn clear_sending(&mut self) {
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

    pub(super) fn push_transmitted(&mut self, character: char) {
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
}
