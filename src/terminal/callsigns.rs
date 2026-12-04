use super::*;

impl Display {
    pub fn enable_callsigns(&mut self) {
        self.callsigns_enabled = true;
        self.refresh_cache_info();
    }

    pub(super) fn refresh_cache_info(&mut self) {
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

    pub(super) fn update_callsigns(&mut self) {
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
                if self
                    .mycallsign
                    .as_deref()
                    .is_some_and(|own| token.split('/').any(|part| part.eq_ignore_ascii_case(own)))
                {
                    start = end;
                    continue;
                }
                let pending = text[start..end]
                    .iter()
                    .any(|entry| entry.2 == TextStyle::Pending);
                let already_shown = self
                    .recent_callsigns
                    .iter()
                    .any(|(name, _)| name.eq_ignore_ascii_case(&token));
                if let Some(entity) = database
                    .lookup(&token)
                    .filter(|_| !pending || already_shown)
                {
                    if !pending {
                        self.callsign_marks[start..end].fill(true);
                    }
                    if !text[start..end]
                        .iter()
                        .any(|entry| entry.0 >= self.callsigns_since)
                    {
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
            !active
                .iter()
                .any(|(active_name, _)| name.eq_ignore_ascii_case(active_name))
                && !self
                    .callsign_corrections
                    .iter()
                    .any(|(old, _)| name.eq_ignore_ascii_case(old))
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
}
