//! Screen layout and drawing: `Display::render` and the pieces it is made of.

use super::*;

/// Rows and widths of each screen area for a given terminal size.
#[derive(Clone, Copy)]
struct Layout {
    columns: usize,
    rows: usize,
    width: usize,
    input_rows: usize,
    graph_rows: usize,
    separator_rows: usize,
    info_rows: usize,
    height: usize,
    ai: Option<Status>,
    ai_width: usize,
    status_limit: usize,
}

impl Display {
    fn layout(&self, columns: usize, rows: usize) -> Layout {
        let width = columns.saturating_sub(1).max(1);
        let input_rows = if self.input.is_none() || rows < 3 {
            0
        } else if columns >= 36 && rows >= 5 + if self.callsigns_enabled { 4 } else { 0 } {
            2
        } else {
            1
        };
        let graph_rows = SIGNAL_GRAPH_ROWS
            * usize::from(
                columns >= 52
                    && rows
                        >= 3 + SIGNAL_GRAPH_ROWS
                            + input_rows
                            + if self.callsigns_enabled { 4 } else { 0 },
            );
        let separator_rows = usize::from(rows >= 4 + input_rows + graph_rows);
        let info_rows = if self.callsigns_enabled {
            rows.saturating_sub(2 + input_rows + graph_rows + separator_rows)
                .min(CALLSIGN_ROWS)
        } else {
            0
        };
        let height = rows
            .saturating_sub(1 + graph_rows + info_rows + separator_rows + input_rows)
            .max(1);
        let ai = self.ollama.filter(|_| width >= 5);
        let ai_width = if ai.is_some() { 5 } else { 0 };
        let status_limit = width.saturating_sub(ai_width);
        Layout {
            columns,
            rows,
            width,
            input_rows,
            graph_rows,
            separator_rows,
            info_rows,
            height,
            ai,
            ai_width,
            status_limit,
        }
    }

    pub(super) fn render(
        &self,
        output: &mut impl Write,
        columns: usize,
        rows: usize,
    ) -> io::Result<()> {
        if let Some(settings) = &self.settings {
            return self.render_settings(output, settings, columns, rows);
        }
        let layout = self.layout(columns, rows);
        write!(output, "\x1b[H\x1b[2J")?;
        if columns < 60 || (columns < 75 && self.mycallsign.is_some()) {
            self.render_compact_status(output, &layout)?;
        } else {
            self.render_status(output, &layout)?;
        }
        if layout.graph_rows > 0 {
            self.render_audio_row(output, &layout)?;
        }
        self.render_callsigns(output, &layout)?;
        if layout.separator_rows > 0 {
            self.render_separator(output, &layout)?;
        }
        write!(
            output,
            "\x1b[{};1H",
            layout.graph_rows + layout.info_rows + layout.separator_rows + 2
        )?;
        if self.help_visible {
            self.render_help(output, &layout)?;
        } else {
            self.render_text(output, &layout)?;
        }
        if layout.input_rows > 0 {
            self.render_suggestions(output, &layout)?;
            self.render_input(output, &layout)?;
        }
        Ok(())
    }

    /// Status line for narrow terminals: plain text, cut to fit.
    fn render_compact_status(&self, output: &mut impl Write, layout: &Layout) -> io::Result<()> {
        let Layout {
            graph_rows,
            status_limit,
            ai,
            ai_width,
            ..
        } = *layout;
        let radio = self
            .radio_frequency
            .map(|value| {
                format!(
                    "RF: {} S. {}",
                    value
                        .map(format_radio_frequency)
                        .unwrap_or_else(|| "?".into()),
                    format_radio_strength(self.radio_strength),
                )
            })
            .unwrap_or_default();
        let make_status = |radio: &str| {
            format!(
                "{}{}{}: {} Hz NR: {} WPM: {}",
                self.mycallsign
                    .as_ref()
                    .map(|call| format!("{call} "))
                    .unwrap_or_default(),
                if radio.is_empty() {
                    String::new()
                } else {
                    format!("{radio}  ")
                },
                if self.radio_frequency.is_some() {
                    "Tone"
                } else {
                    "Freq"
                },
                self.frequency,
                if self.noise_filter { "ON " } else { "OFF" },
                self.wpm,
            )
        };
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
        let mut line = StatusLine::new(output, status_limit.saturating_sub(used));
        line.remaining += ai_width;
        if let Some(status) = ai {
            write_ai_indicator(&mut line, status.phase)?;
        }
        if graph_rows == 0 {
            line.write("  ", style::RESET)?;
            write_meter(&mut line, self.level, self.peak)?;
        }
        Ok(())
    }

    /// Status line with colors: callsign, radio, tone frequency, NR, WPM.
    fn render_status(&self, output: &mut impl Write, layout: &Layout) -> io::Result<()> {
        let Layout {
            graph_rows,
            status_limit,
            ai,
            ai_width,
            ..
        } = *layout;
        let mut status = StatusLine::new(output, status_limit);
        if let Some(callsign) = &self.mycallsign {
            status.write(callsign, style::OWN_CALLSIGN)?;
            status.write("  ", style::DIM)?;
        }
        if let Some(frequency) = self.radio_frequency {
            status.write("RF ", style::LABEL)?;
            status.write(
                &frequency
                    .map(format_radio_frequency)
                    .unwrap_or_else(|| "?".into()),
                style::BOLD,
            )?;
            status.write("  ", style::DIM)?;
            status.write("S. ", style::LABEL)?;
            status.write(&format_radio_strength(self.radio_strength), style::OK)?;
            let tail = format!("  Tone {} Hz  NR OFF  WPM {}", self.frequency, self.wpm,);
            let tail_width: usize = tail.chars().map(|c| c.width().unwrap_or(0)).sum::<usize>() + 4;
            let audio_width = if graph_rows == 0 && status.remaining >= tail_width + 2 + METER_WIDTH
            {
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
            if self.radio_frequency.is_some() {
                "Tone "
            } else {
                "Freq "
            },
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
        Ok(())
    }

    /// Second row: tone indicator, level meter and recent signal graph.
    fn render_audio_row(&self, output: &mut impl Write, layout: &Layout) -> io::Result<()> {
        let width = layout.width;
        write!(output, "\x1b[2;1H")?;
        let mut line = StatusLine::new(output, width);
        let graph_width = width
            .saturating_sub(8 + METER_WIDTH + 1)
            .min(SIGNAL_SAMPLES);
        let graph = signal_graph(&self.signal_history, Instant::now(), graph_width);
        line.write("AUDIO ", style::ACCENT)?;
        let (dot, color) = match self.tone_offset {
            _ if self.transmitting => ("● ", style::ERROR),
            _ if !self.receiving_tone => ("● ", style::MUTED),
            Some(ToneOffset::Higher) => ("●↑", style::WARN),
            Some(ToneOffset::Lower) => ("●↓", style::WARN),
            _ => ("● ", style::OK),
        };
        line.write(dot, color)?;
        write_meter(&mut line, self.level, self.peak)?;
        line.write(" ", style::DIM)?;
        line.write(&graph, style::ACCENT)?;
        Ok(())
    }

    /// Rows with recent callsigns, the CTY error or the cache details.
    fn render_callsigns(&self, output: &mut impl Write, layout: &Layout) -> io::Result<()> {
        let Layout {
            width,
            graph_rows,
            info_rows,
            ..
        } = *layout;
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
                    let character = if character.is_control() {
                        '?'
                    } else {
                        character
                    };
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
        Ok(())
    }

    fn render_separator(&self, output: &mut impl Write, layout: &Layout) -> io::Result<()> {
        let Layout {
            width,
            graph_rows,
            info_rows,
            ..
        } = *layout;
        write!(output, "\x1b[{};1H", graph_rows + info_rows + 2)?;
        let mut line = StatusLine::new(output, width);
        line.write("╭─ LOG ", style::ACCENT)?;
        line.write(&"─".repeat(width.saturating_sub(7)), style::RULE)?;
        Ok(())
    }

    fn render_help(&self, output: &mut impl Write, layout: &Layout) -> io::Result<()> {
        let Layout {
            width,
            graph_rows,
            info_rows,
            separator_rows,
            height,
            ..
        } = *layout;
        for (index, text) in [
            "Commands (type to close; typing / lists them, Tab completes):",
            "/clear       Clear RX/TX text",
            "/clear calls Clear callsigns",
            "/clear audio Clear audio graph",
            "/redraw      Redraw the screen",
            "/settings    Edit the configuration file",
            "/quit        Say 73 and exit (also /exit, or Ctrl-C)",
            "/help        Show this help",
            "//text       Transmit /text",
            "F1..F12      Insert a macro (see [macros] in the config)",
            "Esc          Stop the transmission, or clear the TX bar",
            "Click        Copy a word (Shift+drag selects as usual)",
            "Ctrl+V       Paste in the TX bar (also the middle button)",
        ]
        .iter()
        .take(height)
        .enumerate()
        {
            write!(
                output,
                "\x1b[{};1H",
                graph_rows + info_rows + separator_rows + 2 + index
            )?;
            StatusLine::new(output, width).write(text, style::LABEL)?;
        }
        Ok(())
    }

    /// Index of the first character shown when the text is wrapped to `width`
    /// and only the last `height` rows fit.
    fn first_visible(&self, width: usize, height: usize) -> usize {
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
        *row_starts.front().unwrap_or(&0)
    }

    /// The word of the text under a 1-based screen position, on the current screen.
    pub fn clicked_word(&self, column: usize, row: usize) -> Option<String> {
        let (columns, rows) = terminal_size();
        self.word_at(column, row, columns, rows)
    }

    pub(super) fn word_at(
        &self,
        column: usize,
        row: usize,
        columns: usize,
        rows: usize,
    ) -> Option<String> {
        if self.settings.is_some() || self.help_visible {
            return None;
        }
        let layout = self.layout(columns, rows);
        let first_row = layout.graph_rows + layout.info_rows + layout.separator_rows + 2;
        let target_row = row.checked_sub(first_row)?;
        let target_column = column.checked_sub(1)?;
        // Rows covered by the command suggestions do not show the text.
        let covered = layout.input_rows > 0
            && row + layout.input_rows + self.suggestions.len().min(layout.height) > rows;
        if target_row >= layout.height || covered {
            return None;
        }
        let start = self.first_visible(layout.width, layout.height);
        let (mut line, mut used) = (0, 0);
        let mut clicked = None;
        for (index, (_, character, _)) in self.text.iter().enumerate().skip(start) {
            if *character == '\n' {
                line += 1;
                used = 0;
                continue;
            }
            if used >= layout.width {
                line += 1;
                used = 0;
            }
            let next = used + character.width().unwrap_or(0).max(1);
            if line == target_row && (used..next).contains(&target_column) {
                clicked = Some(index);
                break;
            }
            used = next;
        }
        let clicked = clicked?;
        let blank = |index: usize| self.text[index].1.is_whitespace();
        if blank(clicked) {
            return None;
        }
        // A word wrapped over two rows is still one word.
        let mut begin = clicked;
        while begin > 0 && !blank(begin - 1) {
            begin -= 1;
        }
        let mut end = clicked + 1;
        while end < self.text.len() && !blank(end) {
            end += 1;
        }
        Some(self.text.range(begin..end).map(|entry| entry.1).collect())
    }

    /// Received and transmitted text, wrapped, showing only the last rows.
    fn render_text(&self, output: &mut impl Write, layout: &Layout) -> io::Result<()> {
        let Layout { width, height, .. } = *layout;
        let start = self.first_visible(width, height);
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
                && !matches!(
                    *style,
                    TextStyle::Pending | TextStyle::Transmitted | TextStyle::Sending
                );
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
        Ok(())
    }

    /// The TX bar: border, prompt, typed text or error, cursor position.
    /// Command suggestions, drawn over the bottom of the text area, above the TX bar.
    fn render_suggestions(&self, output: &mut impl Write, layout: &Layout) -> io::Result<()> {
        let Layout {
            rows,
            width,
            input_rows,
            height,
            ..
        } = *layout;
        let count = self.suggestions.len().min(height);
        let first_row = rows.saturating_sub(input_rows + count) + 1;
        for (index, (command, description)) in self.suggestions.iter().take(count).enumerate() {
            write!(output, "\x1b[{};1H\x1b[2K", first_row + index)?;
            let mut line = StatusLine::new(output, width);
            let selected = index == self.suggestion_selected;
            line.write(if selected { "▸ " } else { "  " }, style::TRANSMIT)?;
            line.write(
                &format!("{command:<14}"),
                if selected {
                    style::ACCENT
                } else {
                    style::LABEL
                },
            )?;
            line.write(description, style::MUTED)?;
        }
        Ok(())
    }

    fn render_input(&self, output: &mut impl Write, layout: &Layout) -> io::Result<()> {
        let Layout {
            columns,
            rows,
            width,
            input_rows,
            ..
        } = *layout;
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
        write!(output, "\x1b[{rows};1H")?;
        let prompt = if input_rows == 2 {
            "╰─❯ "
        } else {
            "TX❯ "
        };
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
        Ok(())
    }
}
